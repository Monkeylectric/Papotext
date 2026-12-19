import { useState, useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { AlertCircle } from "lucide-react";
import { translateError } from "@/i18n/errorHelper";
import { createSilenceDetector } from "@utils/silenceDetector";
import TranslateToggle from "@components/TranslateToggle/TranslateToggle";
import FileQueue from "@components/FileQueue/FileQueue";
import LiveTranscription from "@components/LiveTranscription/LiveTranscription";
import LanguageSelect from "@components/LanguageSelect/LanguageSelect";
import style from "./Main.module.css";

const MIN_CHUNK_MS      = 1500; // durée min avant de pouvoir couper
const MAX_CHUNK_MS      = 8000; // durée max avant coupure forcée
const SILENCE_HOLD_MS   = 500;  // silence continu requis pour couper
const SILENCE_THRESHOLD = 0.02; // à ajuster selon micro/environnement

// Formats proposés dans la fenêtre d'ouverture. Pour une vidéo, ffmpeg n'extrait que la
// piste audio (option `-vn` côté Rust) : le reste du traitement est identique
const AUDIO_EXTENSIONS = ["wav", "mp3", "ogg", "flac", "m4a"];
const VIDEO_EXTENSIONS = ["mp4", "mkv", "mov", "webm", "avi", "m4v"];
const MEDIA_EXTENSIONS = new Set([...AUDIO_EXTENSIONS, ...VIDEO_EXTENSIONS]);

// "C:\\son\\Réunion.MP3" → "mp3" (chaîne vide s'il n'y a pas d'extension)
function extensionOf(path) {
    const name = path.split(/[\\/]/).pop();
    const dot = name.lastIndexOf(".");

    return dot === -1 ? "" : name.slice(dot + 1).toLowerCase();
}

function Main({ queue, onCancelQueueItem, transcriptionError, onErrorChange }) {
    const { t }                             = useTranslation();
    const [recording, setRecording]         = useState(false);
    const [liveText, setLiveText]           = useState("");
    const [copiedLive, setCopiedLive]       = useState(false);
    const [translateMode, setTranslateMode] = useState(false);
    const [language, setLanguage]           = useState("auto");
    const [dragging, setDragging]           = useState(false); // fichiers survolant la fenêtre
    const mediaRecorderRef                  = useRef(null);
    const chunkIntervalRef                  = useRef(null);
    const silenceDetectorRef                = useRef(null);
    const promptTokensRef                   = useRef([]);
    const streamRef                         = useRef(null);  // flux micro de la session live
    const stoppingRef                       = useRef(false); // arrêt demandé, dernier morceau en cours
    const liveTextRef                       = useRef("");    // texte live à jour, lisible hors rendu
    const translateRef                      = useRef(translateMode);
    const languageRef                       = useRef(language);

    // Les callbacks du MediaRecorder sont créés une seule fois, au démarrage : ils lisent
    // donc les réglages via des refs, toujours à jour, et non via les variables capturées
    // par la closure (qui resteraient figées à leur valeur du démarrage)
    useEffect(() => { translateRef.current = translateMode; }, [translateMode]);
    useEffect(() => { languageRef.current = language; }, [language]);

    // Démontage (changement de page) pendant un enregistrement : on arrête proprement,
    // sinon le micro continuerait de tourner en boucle et la session serait perdue.
    // stopRecording ne lit que des refs, l'appeler depuis cette closure est donc sûr
    useEffect(() => () => stopRecording(), []);

    const error    = transcriptionError;
    const setError = onErrorChange;

    // Ajoute des fichiers à la file, avec la langue et la traduction choisies maintenant.
    // Les fichiers d'un format non pris en charge (ou un dossier déposé) sont écartés
    async function addFiles(paths) {
        const accepted = paths.filter(path => MEDIA_EXTENSIONS.has(extensionOf(path)));
        const ignored  = paths.length - accepted.length;

        setError(ignored > 0 ? t("queue.ignored", { count: ignored }) : "");

        if (accepted.length === 0) return;

        try {
            // Lu dans les refs : `addFiles` est aussi appelée depuis l'écouteur de dépôt,
            // créé une seule fois au montage (voir plus bas)
            await queue.enqueue(accepted, {
                translate: translateRef.current,
                language: languageRef.current,
            });
        } catch (e) {
            setError(translateError(e));
        }
    }

    // L'écouteur de dépôt est enregistré une seule fois : il appellerait sinon la
    // version de `addFiles` du PREMIER rendu, avec un `t` et des props figés.
    // La ref pointe toujours vers la dernière version (motif « latest ref »)
    const addFilesRef = useRef(addFiles);
    useEffect(() => { addFilesRef.current = addFiles; });

    // Glisser-déposer. Tauri intercepte le dépôt au niveau de la fenêtre et donne les
    // CHEMINS des fichiers. (Le glisser-déposer HTML classique ne donnerait que leur
    // contenu, sans le chemin dont ffmpeg a besoin.)
    useEffect(() => {
        const unlisten = getCurrentWebview().onDragDropEvent((event) => {
            const { type } = event.payload;

            if (type === "enter" || type === "over") {
                setDragging(true);
            } else if (type === "leave") {
                setDragging(false);
            } else if (type === "drop") {
                setDragging(false);
                addFilesRef.current(event.payload.paths);
            }
        });

        return () => { unlisten.then(f => f()); };
    }, []);

    async function selectFiles() {
        const selected = await open({
            multiple: true, // renvoie un tableau de chemins (ou null si on ferme la fenêtre)
            filters: [
                { name: t("main.filters.media"), extensions: [...AUDIO_EXTENSIONS, ...VIDEO_EXTENSIONS] },
                { name: t("main.filters.audio"), extensions: AUDIO_EXTENSIONS },
                { name: t("main.filters.video"), extensions: VIDEO_EXTENSIONS },
            ],
        });

        if (selected) await addFiles(selected);
    }

    // Ajoute un morceau transcrit au texte live (ref pour la sauvegarde, state pour l'affichage)
    function appendLiveText(text) {
        if (!text) return;

        liveTextRef.current = `${liveTextRef.current} ${text}`.trim();
        setLiveText(liveTextRef.current);
    }

    async function startRecording() {
        if (streamRef.current) return; // session déjà en cours

        liveTextRef.current = "";
        setLiveText("");
        setError("");
        promptTokensRef.current = [];
        stoppingRef.current = false;

        try {
            const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
            streamRef.current = stream;
            silenceDetectorRef.current = createSilenceDetector(stream);

            const recordChunk = () => {
                const mediaRecorder = new MediaRecorder(stream);
                mediaRecorderRef.current = mediaRecorder;

                const chunkStart = Date.now();
                let silenceStart = null;
                let hadSpeech = false;

                chunkIntervalRef.current = setInterval(() => {
                    const volume = silenceDetectorRef.current.getVolume();
                    const elapsed = Date.now() - chunkStart;

                    if (volume >= SILENCE_THRESHOLD) {
                        hadSpeech = true;
                        silenceStart = null;
                    } else if (silenceStart === null) {
                        silenceStart = Date.now();
                    }

                    const silenceElapsed = silenceStart ? Date.now() - silenceStart : 0;
                    const shouldStopOnSilence = elapsed >= MIN_CHUNK_MS && silenceElapsed >= SILENCE_HOLD_MS;
                    const shouldStopOnMax = elapsed >= MAX_CHUNK_MS;

                    if ((shouldStopOnSilence || shouldStopOnMax) && mediaRecorder.state === "recording") {
                        clearInterval(chunkIntervalRef.current);
                        mediaRecorder.stop();
                    }
                }, 100);

                mediaRecorder.ondataavailable = async (e) => {
                    try {
                        // Silence pur : on ne transcrit pas
                        if (e.data.size > 0 && hadSpeech) {
                            const arrayBuffer = await e.data.arrayBuffer();
                            const audioData = Array.from(new Uint8Array(arrayBuffer));

                            // Le texte est lu dans la réponse de la commande (et non via un
                            // événement) : il arrive même si la page a été quittée entre-temps
                            const [text, tokens] = await invoke("transcribe_chunk", {
                                audioData,
                                translate: translateRef.current,
                                promptTokens: promptTokensRef.current,
                                language: languageRef.current,
                            });

                            promptTokensRef.current = tokens;
                            appendLiveText(text);
                        }
                    } catch (err) {
                        setError(translateError(err));
                    } finally {
                        // `finally` : on enchaîne quoi qu'il arrive, même après une erreur.
                        // Si l'arrêt a été demandé, CE morceau était le dernier : on clôt la session
                        if (stoppingRef.current) {
                            finishSession();
                        } else {
                            recordChunk();
                        }
                    }
                };

                mediaRecorder.start();
            };

            recordChunk();
            setRecording(true);
        } catch (e) {
            // Échec au démarrage : on relâche le micro s'il avait déjà été obtenu
            streamRef.current?.getTracks().forEach(track => track.stop());
            streamRef.current = null;
            silenceDetectorRef.current?.close();
            silenceDetectorRef.current = null;

            setError(t("live.micError", { message: e.message }));
        }
    }

    // Demande l'arrêt. On ne sauvegarde PAS ici : le dernier morceau n'est pas encore
    // transcrit. C'est son handler `ondataavailable` qui appellera finishSession()
    function stopRecording() {
        if (!streamRef.current || stoppingRef.current) return;

        stoppingRef.current = true;
        clearInterval(chunkIntervalRef.current);
        setRecording(false);

        const recorder = mediaRecorderRef.current;

        // En cours d'enregistrement : stop() déclenche ondataavailable → dernier morceau.
        // Sinon, un morceau est déjà en cours de transcription : son handler verra
        // stoppingRef et clôturera la session lui-même
        if (recorder?.state === "recording") recorder.stop();
    }

    // Clôture de la session, une fois le dernier morceau transcrit
    async function finishSession() {
        // Coupe le micro (l'indicateur d'enregistrement de l'OS s'éteint)
        streamRef.current?.getTracks().forEach(track => track.stop());
        streamRef.current = null;

        // Ferme l'AudioContext de la détection de silence, sinon il reste ouvert
        silenceDetectorRef.current?.close();
        silenceDetectorRef.current = null;

        mediaRecorderRef.current = null;
        promptTokensRef.current = [];

        // Sauvegarde de la session live dans l'historique (une seule entrée pour toute la session)
        // Lu dans la ref : le state `liveText` capturé ici pourrait dater d'un rendu précédent
        const finalText = liveTextRef.current.trim();

        if (finalText.length > 0) {
            try {
                const model = await invoke("get_selected_model");
                const filename = `Live - ${new Date().toLocaleString()}`;

                await invoke("save_transcription", {
                    filename,
                    audioPath: "",   // pas de fichier audio persisté pour une session live
                    text: finalText,
                    model,
                    segments: null,
                });
            } catch (e) {
                console.error("Impossible de sauvegarder la session live :", e);
            }
        }
    }
    
    function copyLiveText(text) {
        navigator.clipboard.writeText(text);

        setCopiedLive(true);
        setTimeout(() => setCopiedLive(false), 2000);
    }
    
    return (
        <div className={style.page}>
            <div className={style.pageHeader}>
                <h1 className={style.pageTitle}>{t("main.title")}</h1>

                <LanguageSelect value={language} onChange={setLanguage} />
                <TranslateToggle value={translateMode} onChange={setTranslateMode} />
            </div>
        
            {/* Section fichier */}
            <FileQueue
                items={queue.items}
                dragging={dragging}
                onSelectFiles={selectFiles}
                onCancelItem={onCancelQueueItem}
                onClearFinished={queue.clearFinished}
            />
        
            {/* Section enregistrement */}
            <LiveTranscription
                recording={recording}
                liveText={liveText}
                copied={copiedLive}
                onStart={startRecording}
                onStop={stopRecording}
                onCopy={copyLiveText}
            />
        
            {error && <div className={style.error}><AlertCircle size={15} /> {error}</div>}
        </div>
    );
}

export default Main;
import { useState, useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { listen } from "@tauri-apps/api/event";
import { AlertCircle } from "lucide-react";
import { translateError } from "@/i18n/errorHelper";
import { createSilenceDetector } from "@utils/silenceDetector";
import TranslateToggle from "@components/TranslateToggle/TranslateToggle";
import FileTranscription from "@components/FileTranscription/FileTranscription";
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

function Main({ isTranscribing, onTranscribingChange, transcriptionProgress, onProgressChange, isCancelling, onCancel, transcriptionError, onErrorChange }) {
    const { t }                             = useTranslation();
    const [audioPath, setAudioPath]         = useState("");
    const [transcription, setTranscription] = useState("");
    const [recording, setRecording]         = useState(false);
    const [liveText, setLiveText]           = useState("");
    const [copiedFile, setCopiedFile]       = useState(false);
    const [copiedLive, setCopiedLive]       = useState(false);
    const [translateMode, setTranslateMode] = useState(false);
    const [language, setLanguage]           = useState("auto");
    const mediaRecorderRef                  = useRef(null);
    const chunkIntervalRef                  = useRef(null);
    const silenceDetectorRef                = useRef(null);
    const transcriptionRef                  = useRef("");
    const segmentsRef                       = useRef({});
    const receivedCountRef                  = useRef(0);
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

    const loading     = isTranscribing;
    const setLoading  = onTranscribingChange;
    const progress    = transcriptionProgress;
    const setProgress = onProgressChange;
    const error       = transcriptionError;
    const setError    = onErrorChange;
    
    useEffect(() => {
        const unlistenProgress = listen("transcription_progress", (e) => {
            // console.log("transcription_progress reçu", e.payload);
            setProgress(e.payload);

            // Afficher le texte partiel au fur et à mesure
            if (e.payload.partial_text && e.payload.segment > 0) {
                receivedCountRef.current += 1;

                // Stocker chaque segment par son index
                segmentsRef.current[e.payload.segment] = e.payload.partial_text;

                // console.log("segments stockés", {...segmentsRef.current});

                // Reconstruire le texte dans l'ordre des segments reçus jusqu'ici
                const ordered = Object.keys(segmentsRef.current)
                    .map(Number)
                    .sort((a, b) => a - b)
                    .map(k => segmentsRef.current[k])
                    .join(" ")
                    .trim();

                // console.log("texte reconstruit", ordered);

                setTranscription(ordered);

                // Afficher le compteur dans l'ordre, pas l'index Rust
                setProgress({
                    ...e.payload,
                    segment: receivedCountRef.current, // 1, 2, 3, 4...
                });
            }
        });

        return () => {
            unlistenProgress.then(f => f());
        };
    }, []);
    
    async function selectFile() {
        const selected = await open({
            multiple: false,
            filters: [
                { name: t("main.filters.media"), extensions: [...AUDIO_EXTENSIONS, ...VIDEO_EXTENSIONS] },
                { name: t("main.filters.audio"), extensions: AUDIO_EXTENSIONS },
                { name: t("main.filters.video"), extensions: VIDEO_EXTENSIONS },
            ],
        });

        if (selected) {
            setAudioPath(selected);
            setTranscription("");
            setError("");
        }
    }
    
    async function transcribe() {
        if (!audioPath || isTranscribing) return;

        setLoading(true);
        setError("");
        setTranscription("");
        transcriptionRef.current = "";
        segmentsRef.current = {};
        receivedCountRef.current  = 0;
        setProgress(null);
        
        try {
            const result = await invoke("transcribe_audio", { audioPath, translate: translateMode, language });
            // setTranscription(result);
        } catch (e) {
            setError(translateError(e));
        } finally {
            setLoading(false);
            setProgress(null);
        }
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
    
    function copyFileText(text) {
        navigator.clipboard.writeText(text);

        setCopiedFile(true);
        setTimeout(() => setCopiedFile(false), 2000);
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
            <FileTranscription
                audioPath={audioPath}
                transcription={transcription}
                loading={loading}
                progress={progress}
                copied={copiedFile}
                onSelectFile={selectFile}
                onTranscribe={transcribe}
                onCopy={copyFileText}
                isCancelling={isCancelling}
                onCancel={onCancel}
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
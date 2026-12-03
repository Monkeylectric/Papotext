import { useState, useEffect } from "react";
import { useTranslation } from "react-i18next";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { listen } from "@tauri-apps/api/event";
import { Check, AlertCircle, WifiOff } from "lucide-react";
import i18n from "@/i18n/index.js";
import { useOnlineStatus } from "@hooks/useOnlineStatus";
import { translateError, errorKey } from "@/i18n/errorHelper";
import ConfirmModal from "@components/ConfirmModal/ConfirmModal";
import ModelCard from "@components/ModelCard/ModelCard";
import LocalModelSection from "@components/LocalModelSection/LocalModelSection";
import CpuSlider from "@components/CpuSlider/CpuSlider";
import TranscriptionModeSelect from "@components/TranscriptionModeSelect/TranscriptionModeSelect";
import VocabularyInput from "@components/VocabularyInput/VocabularyInput";
import style from "./Settings.module.css";

function Settings() {
    const { t }                                 = useTranslation();
    const [selectedModel, setSelectedModel]     = useState("");
    const [availableModels, setAvailableModels] = useState([]);
    const [downloading, setDownloading]         = useState(null);
    const [progress, setProgress]               = useState(0);
    const [error, setError]                     = useState("");
    const [confirmModel, setConfirmModel]       = useState(null);
    const [cpuUsage, setCpuUsage]               = useState(75);
    const [transcriptionMode, setTranscriptionMode] = useState("quality");
    const [vocabulary, setVocabulary]           = useState("");
    const [totalRamMb, setTotalRamMb]           = useState(null);
    const [cancellingDownload, setCancellingDownload] = useState(false);
    const isOnline                              = useOnlineStatus();

    // On ne peut lancer un téléchargement que connecté, et un seul à la fois
    const canDownload = isOnline && downloading === null;

    // Tailles en Mo : l'affichage (unité, séparateur décimal) dépend de la langue
    const MODELS = [
        { name: "ggml-tiny.bin",          label: "Tiny",                                          sizeMb: 75,   desc: t("models.tiny.desc") },
        { name: "ggml-base.bin",          label: "Base",                                          sizeMb: 142,  desc: t("models.base.desc") },
        { name: "ggml-small.bin",         label: "Small",                                         sizeMb: 466,  desc: t("models.small.desc") },
        { name: "ggml-medium.bin",        label: "Medium",                                        sizeMb: 1500, desc: t("models.medium.desc") },
        { name: "ggml-medium-q5_0.bin",   label: t("models.lightLabel", { name: "Medium" }),     sizeMb: 539,  desc: t("models.mediumQ5.desc") },
        { name: "ggml-large-v3.bin",      label: "Large",                                         sizeMb: 2900, desc: t("models.large.desc") },
        { name: "ggml-large-v2-q5_0.bin", label: t("models.lightLabel", { name: "Large" }),      sizeMb: 1080, desc: t("models.largeQ5.desc") },
    ].map(model => ({ ...model, size: formatSize(model.sizeMb) }));

    // 466 → « 466 Mo » ; 1080 → « 1,08 Go » en français, « 1.08 GB » en anglais
    function formatSize(sizeMb) {
        const number = new Intl.NumberFormat(i18n.language, { maximumFractionDigits: 2 });

        return sizeMb < 1000
            ? `${number.format(sizeMb)} ${t("models.unitMb")}`
            : `${number.format(sizeMb / 1000)} ${t("models.unitGb")}`;
    }
    
    useEffect(() => {
        loadData();

        const unlistenProgress = listen("download_progress", (e) => setProgress(e.payload));

        // Émis par le backend à la fin de TOUT téléchargement (succès, erreur, annulation),
        // y compris celui lancé avant d'avoir quitté puis rouvert cette page
        const unlistenEnded = listen("download_ended", () => {
            setDownloading(null);
            setProgress(0);
            setCancellingDownload(false);
            loadData(); // rafraîchit la liste des modèles installés
        });

        // Un téléchargement continue en arrière-plan quand on quitte la page :
        // au retour, on retrouve son modèle, sa progression et l'état de l'annulation
        invoke("get_download_status").then(status => {
            if (!status) return;

            setDownloading(status.modelName);
            setProgress(status.progress);
            setCancellingDownload(status.cancelling);
        });

        return () => {
            unlistenProgress.then(f => f());
            unlistenEnded.then(f => f());
        };
    }, []);
    
    async function loadData() {
        const [model, models, cpu, ram, mode, vocab] = await Promise.all([
            invoke("get_selected_model"),
            invoke("get_available_models"),
            invoke("get_cpu_usage"),
            invoke("get_total_ram_mb"),
            invoke("get_transcription_mode"),
            invoke("get_custom_vocabulary"),
        ]);

        setSelectedModel(model);
        setAvailableModels(models);
        setCpuUsage(cpu);
        setTotalRamMb(ram);
        setTranscriptionMode(mode);
        setVocabulary(vocab);
    }

    // Le backend renvoie le texte nettoyé (espaces, retours à la ligne) : on l'affiche
    // tel qu'il a été enregistré, pour que l'utilisateur voie ce que Whisper recevra
    async function saveVocabulary(value) {
        try {
            setVocabulary(await invoke("set_custom_vocabulary", { vocabulary: value }));
        } catch (e) {
            setError(translateError(e));
        }
    }

    async function updateCpuUsage(value) {
        setCpuUsage(value);
        await invoke("set_cpu_usage", { value });
    }

    async function updateTranscriptionMode(mode) {
        setTranscriptionMode(mode);
        await invoke("set_transcription_mode", { mode });
    }
    
    async function selectModel(modelName) {
        await invoke("set_selected_model", { modelName });
        setSelectedModel(modelName);
    }
    
    async function downloadModel(modelName) {
        setDownloading(modelName);
        setProgress(0);
        setError("");

        // La remise à zéro de l'interface est faite par l'événement `download_ended` ;
        // ici, on ne s'occupe que d'afficher l'éventuelle erreur
        try {
            await invoke("download_model", { modelName });
        } catch (e) {
            // Une annulation volontaire n'est pas une erreur à afficher
            if (errorKey(e) !== "error.model.download_cancelled") {
                setError(translateError(e));
            }
        }
    }

    // Demande l'annulation : le backend arrête le téléchargement, puis émet
    // `download_ended`, qui remet l'interface à zéro
    async function cancelDownload() {
        setCancellingDownload(true);
        await invoke("cancel_download");
    }
    
    async function deleteModel(modelName) {
        try {
            await invoke("delete_model", { modelName });

            if (selectedModel === modelName) {
                await invoke("set_selected_model", { modelName: "ggml-small.bin" });
                setSelectedModel("ggml-small.bin");
            }

            setConfirmModel(null);
            loadData();
        } catch (e) {
            setError(translateError(e));
        }
    }
    
    async function selectLocalFile() {
        const selected = await open({
            filters: [{ name: t("settings.modelFileFilter"), extensions: ["bin"] }],
        });

        if (selected) {
            try {
                const filename = await invoke("import_local_model", { sourcePath: selected });
                await invoke("set_selected_model", { modelName: filename });

                setSelectedModel(filename);
                loadData(); // rafraîchit availableModels pour que le fichier importé apparaisse
            } catch (e) {
                setError(translateError(e));
            }
        }
    }
    
    return (
        <div className={style.page}>
            {/* Modale de confirmation */}
            {confirmModel && (
                <ConfirmModal
                    title={t("settings.deleteConfirmTitle")}
                    message={t("settings.deleteConfirmMsg", { model: confirmModel })}
                    onConfirm={() => deleteModel(confirmModel)}
                    onCancel={() => setConfirmModel(null)}
                />
            )}

            <h1 className={style.pageTitle}>{t("settings.title")}</h1>
        
            {/* Modèles */}
            <div className={style.section}>
                <h2 className={style.sectionTitle}>{t("settings.modelSection")}</h2>
                <p className={style.sectionDesc}>{t("settings.modelDesc")}</p>
        
                <div className={style.activeModel}>
                    <Check size={14} /> {t("settings.activeModel", { activeModel: selectedModel })}
                </div>

                {!isOnline && (
                    <div className={style.offline}>
                        <WifiOff size={15} /> {t("settings.offline")}
                    </div>
                )}

                {/* Grille */}
                <div className={style.modelGrid}>
                    {MODELS.map((model) => {
                        // Seuil heuristique : le modèle seul dépasse ~35% de la RAM totale
                        const ramWarning = totalRamMb !== null && model.sizeMb > totalRamMb * 0.35;

                        return (
                            <ModelCard 
                                key={model.name} 
                                model={model} 
                                isActive={selectedModel === model.name} 
                                isInstalled={availableModels.includes(model.name)} 
                                isDownloading={downloading === model.name}
                                canDownload={canDownload}
                                downloadBlockedReason={!isOnline ? t("settings.offline") : t("settings.downloadBusy")}
                                isCancelling={cancellingDownload}
                                onCancelDownload={cancelDownload}
                                progress={progress}
                                ramWarning={ramWarning} 
                                onUse={() => selectModel(model.name)} 
                                onDelete={() => setConfirmModel(model.name)} 
                                onDownload={() => downloadModel(model.name)}
                            />
                        );
                    })}
                </div>
        
                {downloading && (
                <div className={style.downloadProgress}>
                    <div className={style.downloadLabel}>
                        <span>{t("settings.downloading", { model: downloading })}</span>
                        <span className={style.downloadPercent}>{progress}%</span>
                    </div>
                    <progress value={progress} max="100" />
                </div>
                )}
        
                {error && <div className={style.error}><AlertCircle size={15} /> {error}</div>}
            </div>
        
            {/* Modèle local */}
            <div className={style.section}>
                <h2 className={style.sectionTitle}>{t("settings.localSection")}</h2>
                <LocalModelSection onSelectFile={selectLocalFile} />
            </div>

            {/* Performances */}
            <div className={style.section}>
                <h2 className={style.sectionTitle}>{t("settings.perfSection")}</h2>
                <p className={style.sectionDesc}>{t("settings.perfDesc")}</p>

                <CpuSlider value={cpuUsage} onChange={updateCpuUsage} />
                <TranscriptionModeSelect value={transcriptionMode} onChange={updateTranscriptionMode} />
            </div>

            {/* Vocabulaire personnalisé */}
            <div className={style.section}>
                <h2 className={style.sectionTitle}>{t("vocabulary.section")}</h2>
                <p className={style.sectionDesc}>{t("vocabulary.desc")}</p>

                <VocabularyInput value={vocabulary} onChange={setVocabulary} onSave={saveVocabulary} />
            </div>

            {/* Language */}
            <div className={style.section}>
                <h2 className={style.sectionTitle}>{t("settings.language")}</h2>
                <div style={{ display: "flex", gap: "8px" }}>
                    {["fr", "en"].map(lang => (
                    <button
                        key={lang}
                        onClick={() => i18n.changeLanguage(lang)}
                        style={{ fontWeight: i18n.language === lang ? "bold" : "normal" }}
                    >
                        {lang === "fr" ? "🇫🇷 Français" : "🇬🇧 English"}
                    </button>
                    ))}
                </div>
            </div>
        </div>
    );
}

export default Settings;
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { invoke } from "@tauri-apps/api/core";
import { ChevronDown, FileText, Subtitles, FileJson, FileType, Download, AlertCircle } from "lucide-react";
import { translateError } from "@/i18n/errorHelper";
import style from "./ExportDropdown.module.css";

// Mêmes valeurs que l'enum Rust `ExportFormat`. `subtitles` : format qui n'a de sens
// qu'avec des segments horodatés (masqué pour une session live)
const FORMATS = [
    { format: "txt",  icon: FileText,  subtitles: false },
    { format: "docx", icon: FileType,  subtitles: false },
    { format: "srt",  icon: Subtitles, subtitles: true },
    { format: "vtt",  icon: Subtitles, subtitles: true },
    { format: "json", icon: FileJson,  subtitles: false },
];

// Le backend relit la transcription en base à partir de son id : le fichier exporté
// correspond toujours à la version enregistrée
function ExportDropdown({ transcriptionId, hasSegments }) {
    const { t }             = useTranslation();
    const [open, setOpen]   = useState(false);
    const [error, setError] = useState("");

    // Sans `await` + `catch`, une promesse rejetée (disque plein, dossier protégé…)
    // n'est vue par personne : l'export échoue en silence
    async function runExport(format) {
        setOpen(false);
        setError("");

        try {
            await invoke("export_transcription", { id: transcriptionId, format });
        } catch (e) {
            setError(translateError(e));
        }
    }

    const formats = FORMATS.filter(({ subtitles }) => hasSegments || !subtitles);

    return (
        <div className={style.exportDropdown}>
            <button className={style.exportBtn} onClick={() => setOpen(prev => !prev)}>
                <Download size={14} /> {t("actions.export")} <ChevronDown size={12} />
            </button>
            {open && (
                <div className={style.exportMenu}>
                    {formats.map(({ format, icon: Icon }) => (
                        <button
                            key={format}
                            className={style.exportMenuItem}
                            onClick={() => runExport(format)}
                        >
                            <Icon size={14} /> .{format}
                            <span className={style.exportMenuDesc}>{t(`export.${format}`)}</span>
                        </button>
                    ))}
                </div>
            )}
            {error && (
                <div className={style.exportError} role="alert">
                    <AlertCircle size={13} /> {error}
                </div>
            )}
        </div>
    );
}

export default ExportDropdown;

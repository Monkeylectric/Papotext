import { useState } from "react";
import { useTranslation } from "react-i18next";
import { invoke } from "@tauri-apps/api/core";
import { ChevronDown, FileText, Subtitles, Download, AlertCircle } from "lucide-react";
import { translateError } from "@/i18n/errorHelper";
import style from "./ExportDropdown.module.css";

function ExportDropdown({ text, segments, filename }) {
    const { t }           = useTranslation();
    const [open, setOpen]   = useState(false);
    const [error, setError] = useState("");

    // Sans `await` + `catch`, une promesse rejetée (disque plein, dossier protégé…)
    // n'est vue par personne : l'export échoue en silence
    async function runExport(command, args) {
        setOpen(false);
        setError("");

        try {
            await invoke(command, args);
        } catch (e) {
            setError(translateError(e));
        }
    }

    return (
        <div className={style.exportDropdown}>
            <button className={style.exportBtn} onClick={() => setOpen(prev => !prev)}>
                <Download size={14} /> {t("actions.export")} <ChevronDown size={12} />
            </button>
            {open && (
                <div className={style.exportMenu}>
                    <button className={style.exportMenuItem}
                        onClick={() => runExport("export_as_txt", { text, filename })}
                    >
                        <FileText size={14} /> .txt
                    </button>
                    {segments && (
                        <button className={style.exportMenuItem}
                            onClick={() => runExport("export_as_srt", { segments, filename })}
                        >
                            <Subtitles size={14} /> .srt
                        </button>
                    )}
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
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { FileAudio, Upload, Trash2 } from "lucide-react";
import QueueItem from "./QueueItem";
import style from "./FileQueue.module.css";

// Section « Depuis des fichiers » : zone de dépôt + liste de la file d'attente
function FileQueue({ items, dragging, onSelectFiles, onCancelItem, onClearFinished }) {
    const { t }                   = useTranslation();
    const [copiedId, setCopiedId] = useState(null);

    const hasFinished = items.some(item => ["done", "failed", "cancelled"].includes(item.status));

    function copyText(item) {
        navigator.clipboard.writeText(item.text);

        setCopiedId(item.id);
        setTimeout(() => setCopiedId(current => current === item.id ? null : current), 2000);
    }

    return (
        <div className={style.section}>
            <h2 className={style.sectionTitle}><FileAudio size={16} /> {t("main.fromFile")}</h2>

            {/* Le dépôt lui-même est capté par Tauri sur toute la fenêtre (voir Main) :
                cette zone ne sert qu'à le montrer, et à choisir des fichiers au clic */}
            <div className={`${style.dropZone} ${dragging ? style.dropZoneActive : ""}`}>
                <Upload size={22} className={style.dropIcon} />

                {dragging ? (
                    <p className={style.dropText}>{t("queue.dropActive")}</p>
                ) : (
                    <>
                        <button className={style.btnPrimary} onClick={onSelectFiles}>
                            {t("main.chooseFile")}
                        </button>
                        <p className={style.dropText}>{t("queue.dropHint")}</p>
                    </>
                )}
            </div>

            {items.length > 0 && (
                <>
                    <ul className={style.list}>
                        {items.map(item => (
                            <QueueItem
                                key={item.id}
                                item={item}
                                copied={copiedId === item.id}
                                onCopy={copyText}
                                onCancel={onCancelItem}
                            />
                        ))}
                    </ul>

                    {hasFinished && (
                        <button className={style.btnClear} onClick={onClearFinished}>
                            <Trash2 size={14} /> {t("queue.clearFinished")}
                        </button>
                    )}
                </>
            )}
        </div>
    );
}

export default FileQueue;

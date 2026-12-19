import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Clock, Loader2, CircleCheck, AlertCircle, Ban, X, Copy, Check, Eye, EyeOff } from "lucide-react";
import { translateError } from "@/i18n/errorHelper";
import style from "./FileQueue.module.css";

// Icône de chaque statut (mêmes valeurs que l'enum Rust `QueueStatus`)
const STATUS_ICONS = {
    pending:   <Clock size={15} />,
    running:   <Loader2 size={15} className="spinning" />,
    done:      <CircleCheck size={15} />,
    failed:    <AlertCircle size={15} />,
    cancelled: <Ban size={15} />,
};

// Une ligne de la file : nom, statut, progression, actions, et texte
function QueueItem({ item, copied, onCopy, onCancel }) {
    const { t }                 = useTranslation();
    const [showText, setShowText] = useState(false);

    const isRunning   = item.status === "running";
    const canCancel   = item.status === "pending" || (isRunning && !item.cancelling);
    const isDone      = item.status === "done";

    // Pendant la transcription, le texte partiel s'affiche tout seul ;
    // une fois terminé, il est replié derrière « Voir le texte »
    const textVisible = item.text && (isRunning || (isDone && showText));

    return (
        <li className={`${style.item} ${style[item.status]}`}>
            <div className={style.itemHeader}>
                <span className={style.statusIcon}>{STATUS_ICONS[item.status]}</span>

                <span className={style.fileName} title={item.fileName}>{item.fileName}</span>

                <span className={style.statusLabel}>
                    {item.cancelling ? t("queue.cancelling") : t(`queue.status.${item.status}`)}
                </span>

                {isDone && (
                    <>
                        <button
                            className={style.btnIcon}
                            onClick={() => setShowText(shown => !shown)}
                            title={showText ? t("queue.hideText") : t("queue.showText")}
                            aria-label={showText ? t("queue.hideText") : t("queue.showText")}
                        >
                            {showText ? <EyeOff size={14} /> : <Eye size={14} />}
                        </button>
                        <button
                            className={style.btnIcon}
                            onClick={() => onCopy(item)}
                            title={t("actions.copy")}
                            aria-label={t("actions.copy")}
                        >
                            {copied ? <Check size={14} /> : <Copy size={14} />}
                        </button>
                    </>
                )}

                {canCancel && (
                    <button
                        className={`${style.btnIcon} ${style.btnDanger}`}
                        onClick={() => onCancel(item)}
                        title={t("main.cancel")}
                        aria-label={t("main.cancel")}
                    >
                        <X size={14} />
                    </button>
                )}
            </div>

            {isRunning && (
                <div className={style.progress}>
                    <div className={style.progressLabel}>
                        <span>{t("main.segment", { current: item.segmentsDone, total: item.segmentsTotal || "…" })}</span>
                        <span>{item.percent}%</span>
                    </div>
                    <progress value={item.percent} max="100" />
                </div>
            )}

            {item.status === "failed" && item.error && (
                <p className={style.itemError}>{translateError(item.error)}</p>
            )}

            {textVisible && <div className={style.itemText}>{item.text}</div>}
        </li>
    );
}

export default QueueItem;

import { useTranslation } from "react-i18next";
import { Download, Trash2, Check, Loader2, AlertTriangle, X } from "lucide-react";
import style from "./ModelCard.module.css";

function ModelCard({
    model,
    isActive,
    isInstalled,
    isDownloading,
    canDownload,
    downloadBlockedReason,
    isCancelling,
    progress,
    ramWarning,
    onUse,
    onDelete,
    onDownload,
    onCancelDownload,
}) {
    const { t } = useTranslation();

    return (
        <div className={`${style.modelCard} ${isActive ? style.modelCardActive : ""}`}>
            <div className={style.modelCardHeader}>
                <div className={style.modelCardTitle}>
                    <span className={style.modelCardLabel}>{model.label}</span>
                    <span className={style.modelCardSize}>{model.size}</span>
                </div>
                {isActive && (
                    <span className={style.badgeActive}>
                        <Check size={13} /> {t("settings.activeModelCard")}
                    </span>
                )}
                {ramWarning && !isActive && (
                    <span className={style.badgeWarning} title={t("settings.ramWarningTooltip")}>
                        <AlertTriangle size={13} /> {t("settings.ramWarningBadge")}
                    </span>
                )}
            </div>

            <p className={style.modelCardDesc}>{model.desc}</p>

            <div className={style.modelCardActions}>
                {!isActive && isInstalled && (
                    <>
                        <button className={style.btnUse} onClick={onUse}>
                            {t("actions.use")}
                        </button>
                        {model.name !== "ggml-small.bin" && (
                            <button className={style.btnDelete} onClick={onDelete}>
                                <Trash2 size={14} />
                            </button>
                        )}
                    </>
                )}
                {!isInstalled && !isDownloading && (
                    <button
                        className={style.btnDownload}
                        onClick={onDownload}
                        disabled={!canDownload}
                        title={canDownload ? undefined : downloadBlockedReason}
                    >
                        <Download size={14} /> {t("actions.download")}
                    </button>
                )}
                {isDownloading && (
                    <>
                        <span className={style.downloadingLabel}>
                            <Loader2 size={14} className="spinning" /> {progress}%
                        </span>
                        <button
                            className={style.btnCancelDownload}
                            onClick={onCancelDownload}
                            disabled={isCancelling}
                        >
                            <X size={14} /> {isCancelling ? t("actions.cancelling") : t("actions.cancel")}
                        </button>
                    </>
                )}
            </div>
        </div>
    );
}

export default ModelCard;
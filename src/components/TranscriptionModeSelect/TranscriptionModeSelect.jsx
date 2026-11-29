import { useTranslation } from "react-i18next";
import { Gauge, Zap } from "lucide-react";
import style from "./TranscriptionModeSelect.module.css";

// Valeurs identiques à l'enum Rust `TranscriptionMode` (serde rename_all = "lowercase")
const MODES = [
    { value: "quality", icon: Gauge },
    { value: "fast",    icon: Zap },
];

function TranscriptionModeSelect({ value, onChange }) {
    const { t } = useTranslation();

    return (
        <>
            <div className={style.row}>
                <span className={style.label}>{t("transcriptionMode.label")}</span>

                {/* Vrais boutons radio : navigation au clavier et lecteurs d'écran inclus */}
                <div className={style.options} role="radiogroup" aria-label={t("transcriptionMode.label")}>
                    {MODES.map(({ value: mode, icon: Icon }) => (
                        <label
                            key={mode}
                            className={`${style.option} ${value === mode ? style.optionActive : ""}`}
                        >
                            <input
                                type="radio"
                                name="transcription-mode"
                                value={mode}
                                checked={value === mode}
                                onChange={() => onChange(mode)}
                                className={style.radio}
                            />
                            <Icon size={14} /> {t(`transcriptionMode.${mode}`)}
                        </label>
                    ))}
                </div>
            </div>
            <p className={style.hint}>{t(`transcriptionMode.${value}Hint`)}</p>
        </>
    );
}

export default TranscriptionModeSelect;

import { useTranslation } from "react-i18next";
import style from "./VocabularyInput.module.css";

// Même valeur que `MAX_VOCABULARY_CHARS` côté Rust (settings.rs)
const MAX_CHARS = 400;

// Zone de saisie du vocabulaire personnalisé.
// `onChange` met à jour l'affichage à chaque frappe ; `onSave` n'est appelé qu'à la
// sortie du champ, pour ne pas réécrire le fichier de réglages à chaque touche
function VocabularyInput({ value, onChange, onSave }) {
    const { t } = useTranslation();

    return (
        <div className={style.wrapper}>
            <label htmlFor="custom-vocabulary" className={style.label}>
                {t("vocabulary.label")}
            </label>

            <textarea
                id="custom-vocabulary"
                className={style.textarea}
                value={value}
                maxLength={MAX_CHARS}
                rows={3}
                placeholder={t("vocabulary.placeholder")}
                onChange={e => onChange(e.target.value)}
                onBlur={e => onSave(e.target.value)}
            />

            <div className={style.footer}>
                <p className={style.hint}>{t("vocabulary.hint")}</p>
                <span className={style.counter}>{value.length} / {MAX_CHARS}</span>
            </div>
        </div>
    );
}

export default VocabularyInput;

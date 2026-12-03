import { useState, useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import style from "./SegmentedText.module.css";

const TRUNCATE_LIMIT = 2000;

// `onSegmentClick` (facultatif) : appelé avec le segment cliqué. Sans lui, le texte
// reste un simple texte, non interactif
function SegmentedText({ text, segments, activeSegIdx, readonly = false, onSegmentClick }) {
    const { t }                   = useTranslation();
    const [expanded, setExpanded] = useState(false);
    const containerRef            = useRef(null);

    // Garde le segment lu visible : si la lecture le fait sortir de la zone (scrollable,
    // 300 px max), on fait défiler CETTE zone seulement, pas toute la page
    useEffect(() => {
        const container = containerRef.current;
        const active = container?.querySelector(`[data-seg="${activeSegIdx}"]`);
        if (!active) return;

        // `offsetTop` est mesuré depuis le conteneur, grâce à son `position: relative`
        const top = active.offsetTop;
        const bottom = top + active.offsetHeight;
        const isVisible = top >= container.scrollTop
            && bottom <= container.scrollTop + container.clientHeight;

        if (!isVisible) {
            container.scrollTo({ top: top - container.clientHeight / 3, behavior: "smooth" });
        }
    }, [activeSegIdx]);

    // Pas de truncation si audio actif
    const shouldTruncate = !segments && !readonly && text?.length > TRUNCATE_LIMIT;
    const displayText = shouldTruncate && !expanded
        ? text.slice(0, TRUNCATE_LIMIT)
        : text;

    // Un <span> cliquable n'est pas accessible au clavier par défaut : `role="button"`
    // l'annonce comme un bouton aux lecteurs d'écran, `tabIndex={0}` le rend atteignable
    // avec Tab, et Entrée / Espace le déclenchent comme un vrai bouton
    function interactiveProps(seg) {
        if (!onSegmentClick) return {};

        return {
            role: "button",
            tabIndex: 0,
            title: t("history.playFromHere"),
            onClick: () => onSegmentClick(seg),
            onKeyDown: (e) => {
                if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault(); // Espace ferait sinon défiler la zone
                    onSegmentClick(seg);
                }
            },
        };
    }

    const segmentClass = (idx) => [
        idx === activeSegIdx ? style.segmentHighlight : style.segment,
        onSegmentClick ? style.clickable : "",
    ].join(" ");

    const content = segments?.length > 0
        ? segments.map((seg, idx) => (
            <span
                key={idx}
                data-seg={idx}
                className={segmentClass(idx)}
                {...interactiveProps(seg)}
            >
                {seg.text}{" "}
            </span>
        ))
        : displayText;

    return (
        <div ref={containerRef} className={`${style.text} ${readonly ? style.readonly : ""}`}>
            {content}
            {shouldTruncate && !expanded && (
                <>
                    <span className={style.truncateEllipsis}>...</span>
                    <button className={style.btnExpand} onClick={() => setExpanded(true)}>
                        {t("edit.expand", { count: text.length })}
                    </button>
                </>
            )}
        </div>
    );
}

export default SegmentedText;

import style from "./Highlight.module.css";

// Marqueurs placés par le backend autour des mots trouvés (MATCH_START / MATCH_END
// dans history.rs) : des caractères Unicode « à usage privé », absents d'un texte normal
const MATCH_START = "";
const MATCH_END   = "";

// Les parenthèses CAPTURANTES gardent les morceaux trouvés dans le résultat de `split` :
// "a [b] c" (avec [ ] pour les marqueurs) → ["a ", "[b]", " c"]
const MATCH_PATTERN = new RegExp(`(${MATCH_START}[^${MATCH_END}]*${MATCH_END})`);

// Affiche un texte en surlignant les mots trouvés.
//
// Pas de `dangerouslySetInnerHTML` : chaque morceau est un enfant React ordinaire,
// échappé par React. Un texte transcrit qui contiendrait « <script> » s'affiche donc
// tel quel, sans jamais être interprété comme du HTML
function Highlight({ text }) {
    return text.split(MATCH_PATTERN).map((part, index) =>
        part.startsWith(MATCH_START)
            ? <mark key={index} className={style.match}>{part.slice(1, -1)}</mark>
            : part
    );
}

export default Highlight;

import i18n from "./index.js";

// Une erreur de commande Tauri arrive sous deux formes :
// * un objet `{ key, detail? }` (AppError côté Rust, modules migrés)
// * une chaîne : clé i18n, JSON `{ key, ... }`, ou message brut (anciens modules)
function normalize(raw) {
    if (raw && typeof raw === "object" && raw.key) return raw;

    try {
        const parsed = JSON.parse(raw);
        if (parsed?.key) return parsed;
    } catch { /* pas du JSON */ }

    return { key: String(raw) };
}

// Clé i18n de l'erreur, pour comparer (ex. annulation volontaire)
export function errorKey(raw) {
    return normalize(raw).key;
}

export function translateError(raw) {
    const error = normalize(raw);

    // Interpolation avec detail/segment ; si la clé est inconnue,
    // i18next renvoie la clé elle-même : c'est alors un message brut (libs externes)
    return i18n.t(error.key, error);
}

import { useSyncExternalStore } from "react";

// S'abonne aux événements "online" / "offline" du navigateur (WebView2)
function subscribe(callback) {
    window.addEventListener("online", callback);
    window.addEventListener("offline", callback);

    // Fonction de désabonnement, appelée par React au démontage
    return () => {
        window.removeEventListener("online", callback);
        window.removeEventListener("offline", callback);
    };
}

// Lit la valeur actuelle
function getSnapshot() {
    return navigator.onLine;
}

/**
 * Indique si la machine est connectée à un réseau
 *
 * `useSyncExternalStore` est le hook React prévu pour lire une source de données
 * extérieure à React (ici le navigateur) : il relit la valeur à chaque événement
 * et redessine le composant si elle a changé
 *
 * Attention : `false` est fiable (aucun réseau), mais `true` signifie seulement
 * « connecté à un réseau », pas forcément « Internet accessible » (ex. Wi-Fi
 * d'hôtel non authentifié). Le Rust gère ce cas avec ses délais d'attente
 */
export function useOnlineStatus() {
    return useSyncExternalStore(subscribe, getSnapshot);
}

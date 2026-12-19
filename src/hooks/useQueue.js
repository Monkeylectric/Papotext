import { useState, useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

// Remplace l'élément de même id, ou l'ajoute à la fin s'il est nouveau
function upsert(items, item) {
    const index = items.findIndex(existing => existing.id === item.id);

    if (index === -1) return [...items, item];

    const copy = [...items];
    copy[index] = item;
    return copy;
}

// File d'attente des transcriptions de fichiers.
//
// La file vit dans le backend (queue.rs) : ce hook n'en est qu'un reflet. Il est utilisé
// dans App, qui n'est jamais démonté : la liste et la progression restent donc à jour
// même quand on est sur la page Historique ou Paramètres.
//
// Les commandes ne renvoient rien : chaque changement arrive par les événements, dans
// l'ordre où le backend l'a fait. Si `enqueue` renvoyait la liste, cette copie pourrait
// arriver APRÈS un événement plus récent (« en cours ») et l'écraser
export function useQueue() {
    const [items, setItems] = useState([]);

    useEffect(() => {
        // Forme fonctionnelle `setItems(prev => ...)` : on part toujours de la liste
        // à jour, et non de celle capturée par la closure lors du premier rendu
        const unlistenItem = listen("queue_item", (e) => {
            setItems(prev => upsert(prev, e.payload));
        });

        const unlistenRemoved = listen("queue_items_removed", (e) => {
            const removed = new Set(e.payload);
            setItems(prev => prev.filter(item => !removed.has(item.id)));
        });

        // État initial (la file est vide au lancement, mais utile après un rechargement à chaud)
        invoke("get_queue").then(setItems);

        return () => {
            unlistenItem.then(f => f());
            unlistenRemoved.then(f => f());
        };
    }, []);

    return {
        items,
        // `options` : { translate, language }, figés pour ces fichiers
        enqueue: (paths, options) => invoke("enqueue_files", { paths, ...options }),
        cancel: (id) => invoke("cancel_queue_item", { id }),
        clearFinished: () => invoke("clear_finished_queue"),
    };
}

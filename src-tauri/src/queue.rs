//! File d'attente des transcriptions de fichiers
//!
//! ```text
//!   front ── enqueue_files ──▶ Queue (Mutex dans AppState) ── canal mpsc ──▶ worker
//!     ▲                              │                                         │
//!     └────── événement "queue_item" ◀──── chaque changement d'un élément ─────┘
//! ```
//!
//! * `Queue` garde la liste affichée par le front (statut, progression, texte…).
//! * Chaque fichier ajouté envoie aussi un `Job` dans un canal `tokio::sync::mpsc`.
//! * UNE seule tâche, le worker, lit ce canal et transcrit les fichiers un par un.
//!   Comme il n'y a qu'un consommateur, deux transcriptions de fichiers ne peuvent
//!   jamais tourner en même temps : c'est garanti par construction, sans verrou dédié.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{Emitter, Manager};
use tokio::sync::mpsc;

use crate::AppState;
use crate::audio::{self, Progress};
use crate::errors::AppError;

/// Émis à chaque ajout ou changement d'un élément (payload : l'élément complet)
const ITEM_EVENT: &str = "queue_item";

/// Émis quand des éléments sont retirés de la liste (payload : leurs ids)
const REMOVED_EVENT: &str = "queue_items_removed";

/// Étape de vie d'un fichier dans la file
#[derive(serde::Serialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum QueueStatus {
    Pending,   // En attente de son tour
    Running,   // En cours de transcription
    Done,      // Terminé (et enregistré dans l'historique)
    Failed,    // Erreur
    Cancelled, // Annulé par l'utilisateur
}

impl QueueStatus {
    /// Le fichier ne bougera plus : il peut être retiré de la liste
    fn is_finished(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

/// Un fichier de la file, tel que le front l'affiche
#[derive(serde::Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct QueueItem {
    id: u64,
    file_name: String,
    status: QueueStatus,
    /// Annulation demandée pendant la transcription (le statut passe à `Cancelled`
    /// quand Whisper s'est effectivement arrêté)
    cancelling: bool,
    segments_done: usize,
    segments_total: usize,
    percent: u32,
    /// Texte partiel pendant la transcription, puis texte final
    text: String,
    /// Erreur au format attendu par `translateError` côté front (`{ key, detail? }`)
    error: Option<serde_json::Value>,

    /// Texte de chaque segment, indexé par sa position dans le fichier.
    /// Les segments se terminent dans le désordre (ils sont transcrits en parallèle) :
    /// une `BTreeMap` garde ses clés TRIÉES, il suffit donc de la parcourir pour
    /// reconstituer le texte dans l'ordre. `skip` : le front n'en a pas besoin
    #[serde(skip)]
    parts: BTreeMap<usize, String>,

    /// Flag d'annulation propre à ce fichier, partagé avec le `Job` correspondant
    #[serde(skip)]
    cancel: Arc<AtomicBool>,
}

impl QueueItem {
    /// Passe de « en attente » à « en cours »
    ///
    /// Renvoie `false` si le fichier a été annulé pendant qu'il attendait son tour :
    /// le worker le saute alors
    fn start(&mut self) -> bool {
        if self.status != QueueStatus::Pending {
            return false;
        }

        self.status = QueueStatus::Running;
        true
    }

    /// Demande l'annulation
    ///
    /// Renvoie `true` si quelque chose a changé (le front doit alors être prévenu)
    fn cancel(&mut self) -> bool {
        match self.status {
            // Pas encore commencé : annulé immédiatement
            QueueStatus::Pending => {
                self.cancel.store(true, Ordering::SeqCst);
                self.status = QueueStatus::Cancelled;
                true
            }
            // En cours : on lève le flag, surveillé par ffmpeg/Whisper ; le statut
            // passera à `Cancelled` quand `transcribe_file` rendra la main
            QueueStatus::Running if !self.cancelling => {
                self.cancel.store(true, Ordering::SeqCst);
                self.cancelling = true;
                true
            }
            // Déjà terminé, ou annulation déjà demandée : rien à faire
            _ => false,
        }
    }

    /// Intègre une étape de progression envoyée par `audio::transcribe_file`
    fn record_progress(&mut self, progress: Progress) {
        match progress {
            Progress::Started { total } => {
                self.segments_total = total;
            }
            Progress::Segment { index, total, text } => {
                self.segments_total = total;
                self.parts.insert(index, text);
                self.segments_done = self.parts.len();

                // Même assemblage que le texte final : segments non vides, séparés d'un espace
                self.text = self.parts
                    .values()
                    .filter(|part| !part.is_empty())
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(" ");
            }
        }

        self.percent = percent(self.segments_done, self.segments_total);
    }

    /// Enregistre le résultat final
    fn finish(&mut self, result: Result<String, AppError>) {
        self.cancelling = false;

        match result {
            Ok(text) => {
                self.status = QueueStatus::Done;
                self.text = text;
                self.percent = 100;
            }
            // Une annulation n'est pas une erreur à afficher
            Err(AppError::TranscriptionCancelled) => {
                self.status = QueueStatus::Cancelled;
            }
            Err(error) => {
                self.status = QueueStatus::Failed;
                // Sérialisé avec le même format que les erreurs des commandes
                self.error = serde_json::to_value(&error).ok();
            }
        }

        // Le texte par segment ne sert plus : on libère la mémoire
        self.parts.clear();
    }
}

/// Pourcentage entier, sans division par zéro
fn percent(done: usize, total: usize) -> u32 {
    if total == 0 {
        return 0;
    }

    (done.min(total) * 100 / total) as u32
}

/// Ce que le worker reçoit par le canal : de quoi transcrire UN fichier
pub struct Job {
    id: u64,
    path: String,
    translate: bool,
    language: String,
    cancel: Arc<AtomicBool>,
}

/// La file elle-même, rangée dans `AppState` derrière un `Mutex`
pub struct Queue {
    items: Vec<QueueItem>, // Dans l'ordre d'arrivée
    next_id: u64,
    /// Côté « envoi » du canal ; le côté « réception » appartient au worker
    sender: mpsc::UnboundedSender<Job>,
}

impl Queue {
    pub fn new(sender: mpsc::UnboundedSender<Job>) -> Self {
        Queue { items: Vec::new(), next_id: 1, sender }
    }

    fn item_mut(&mut self, id: u64) -> Option<&mut QueueItem> {
        self.items.iter_mut().find(|item| item.id == id)
    }

    /// Ajoute un fichier : un élément dans la liste, et un `Job` dans le canal
    ///
    /// Renvoie l'élément créé, pour prévenir le front
    fn push(&mut self, path: String, translate: bool, language: String) -> Result<&QueueItem, AppError> {
        let id = self.next_id;
        self.next_id += 1;

        let file_name = Path::new(&path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&path)
            .to_string();

        // Le même flag dans le Job (lu par la transcription) et dans l'élément (levé par
        // `cancel_queue_item`) : `Arc::clone` copie le pointeur, pas le booléen
        let cancel = Arc::new(AtomicBool::new(false));

        // Envoyé AVANT l'ajout à la liste : si le worker n'existe plus (`send` échoue),
        // on n'affiche pas un fichier qui resterait « en attente » pour toujours
        self.sender
            .send(Job { id, path, translate, language, cancel: cancel.clone() })
            .map_err(|_| AppError::QueueStopped)?;

        self.items.push(QueueItem {
            id,
            file_name,
            status: QueueStatus::Pending,
            cancelling: false,
            segments_done: 0,
            segments_total: 0,
            percent: 0,
            text: String::new(),
            error: None,
            parts: BTreeMap::new(),
            cancel,
        });

        Ok(self.items.last().expect("élément tout juste ajouté"))
    }

    /// Retire les fichiers terminés (réussis, en erreur ou annulés)
    ///
    /// Renvoie les ids retirés
    fn remove_finished(&mut self) -> Vec<u64> {
        let removed = self.items
            .iter()
            .filter(|item| item.status.is_finished())
            .map(|item| item.id)
            .collect();

        // `retain` garde les éléments pour lesquels la closure renvoie `true`
        self.items.retain(|item| !item.status.is_finished());

        removed
    }
}

/// Modifie un élément sous verrou, puis envoie sa nouvelle version au front
///
/// `change` est une closure `FnOnce` : appelée une seule fois, elle peut consommer ce
/// qu'elle capture (le `Result` final, par exemple). Son résultat est renvoyé tel quel,
/// ou `None` si l'élément n'existe plus (retiré de la liste entre-temps)
fn update_item<R>(
    app: &tauri::AppHandle,
    id: u64,
    change: impl FnOnce(&mut QueueItem) -> R,
) -> Option<R> {
    let state = app.state::<AppState>();
    let mut queue = state.queue.lock().ok()?;
    let item = queue.item_mut(id)?;

    let result = change(item);

    // Émis sous verrou : les événements partent dans l'ordre exact des modifications
    let _ = app.emit(ITEM_EVENT, &*item);

    Some(result)
}

/// Boucle du worker : transcrit les fichiers un par un, dans l'ordre d'arrivée
///
/// Lancée une seule fois au démarrage de l'application. `recv()` attend (sans
/// consommer de CPU) qu'un `Job` arrive ; il ne renvoie `None` que si TOUS les
/// émetteurs ont été détruits, ce qui n'arrive qu'à la fermeture de l'application
pub async fn worker(app: tauri::AppHandle, mut receiver: mpsc::UnboundedReceiver<Job>) {
    while let Some(job) = receiver.recv().await {
        // Annulé ou retiré pendant qu'il attendait : on passe au suivant
        if !update_item(&app, job.id, QueueItem::start).unwrap_or(false) {
            continue;
        }

        // Appelée par la transcription à chaque étape. Elle n'emprunte que `app` et
        // `job.id` : elle est donc `Sync`, comme l'exige `transcribe_file`
        let on_progress = |progress: Progress| {
            update_item(&app, job.id, |item| item.record_progress(progress));
        };

        let result = audio::transcribe_file(
            job.path,
            app.clone(),
            job.translate,
            job.language,
            job.cancel,
            &on_progress,
        ).await;

        update_item(&app, job.id, |item| item.finish(result));
    }
}

/// Ajoute des fichiers à la file
///
/// La langue et la traduction sont figées au moment de l'ajout : changer ces réglages
/// ensuite ne modifie pas les fichiers déjà dans la file
///
/// # Errors
/// * `error.audio.queue_stopped` si le worker ne tourne plus
#[tauri::command]
pub fn enqueue_files(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    paths: Vec<String>,
    translate: bool,
    language: String,
) -> Result<(), AppError> {
    let mut queue = state.queue.lock()?;

    for path in paths {
        let item = queue.push(path, translate, language.clone())?;

        // Toujours sous verrou : si le worker reçoit déjà ce Job, il attend le verrou pour
        // passer l'élément « en cours ». Le front reçoit donc forcément « en attente »
        // AVANT « en cours », jamais l'inverse
        app.emit(ITEM_EVENT, item)?;
    }

    Ok(())
}

/// Annule un fichier : retiré de l'attente, ou interrompu s'il est en cours
#[tauri::command]
pub fn cancel_queue_item(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    id: u64,
) -> Result<(), AppError> {
    let mut queue = state.queue.lock()?;

    if let Some(item) = queue.item_mut(id) {
        if item.cancel() {
            app.emit(ITEM_EVENT, &*item)?;
        }
    }

    Ok(())
}

/// Contenu actuel de la file (au montage du front)
#[tauri::command]
pub fn get_queue(state: tauri::State<'_, AppState>) -> Result<Vec<QueueItem>, AppError> {
    Ok(state.queue.lock()?.items.clone())
}

/// Retire de la liste les fichiers terminés (ils restent dans l'historique)
#[tauri::command]
pub fn clear_finished_queue(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<(), AppError> {
    let removed = state.queue.lock()?.remove_finished();

    if !removed.is_empty() {
        app.emit(REMOVED_EVENT, removed)?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// File de test, avec le récepteur du canal pour vérifier les Jobs envoyés
    fn queue() -> (Queue, mpsc::UnboundedReceiver<Job>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (Queue::new(sender), receiver)
    }

    /// Ajoute un fichier et renvoie son id
    fn push(queue: &mut Queue, path: &str) -> u64 {
        queue.push(path.into(), false, "auto".into()).unwrap().id
    }

    #[test]
    fn push_lists_the_item_and_sends_a_job() {
        let (mut queue, mut receiver) = queue();

        let first = push(&mut queue, "C:/audio/reunion.mp3");
        let second = push(&mut queue, "/home/moi/cours.mp4");

        assert_ne!(first, second);
        assert_eq!(queue.items[0].file_name, "reunion.mp3");
        assert_eq!(queue.items[1].file_name, "cours.mp4");
        assert_eq!(queue.items[0].status, QueueStatus::Pending);

        // Les Jobs arrivent dans l'ordre d'ajout (`try_recv` : sans attendre)
        assert_eq!(receiver.try_recv().unwrap().id, first);
        assert_eq!(receiver.try_recv().unwrap().id, second);
    }

    #[test]
    fn push_fails_when_the_worker_is_gone() {
        let (mut queue, receiver) = queue();
        drop(receiver); // plus personne pour recevoir

        assert!(matches!(
            queue.push("a.mp3".into(), false, "auto".into()),
            Err(AppError::QueueStopped),
        ));
        assert!(queue.items.is_empty());
    }

    #[test]
    fn cancelled_pending_item_is_skipped_by_the_worker() {
        let (mut queue, mut receiver) = queue();
        let id = push(&mut queue, "a.mp3");
        let job = receiver.try_recv().unwrap();

        let item = queue.item_mut(id).unwrap();
        assert!(item.cancel());
        assert_eq!(item.status, QueueStatus::Cancelled);

        // Le Job partage le flag de l'élément…
        assert!(job.cancel.load(Ordering::SeqCst));
        // …et le worker refusera de le démarrer
        assert!(!item.start());
    }

    #[test]
    fn cancelling_a_running_item_waits_for_the_transcription() {
        let (mut queue, _receiver) = queue();
        let id = push(&mut queue, "a.mp3");
        let item = queue.item_mut(id).unwrap();
        item.start();

        assert!(item.cancel());
        assert_eq!(item.status, QueueStatus::Running);
        assert!(item.cancelling);

        // Une seconde demande ne change rien
        assert!(!item.cancel());

        // La transcription s'arrête et renvoie « annulée »
        item.finish(Err(AppError::TranscriptionCancelled));
        assert_eq!(item.status, QueueStatus::Cancelled);
        assert!(!item.cancelling);
        assert!(item.error.is_none());
    }

    #[test]
    fn finished_item_cannot_be_cancelled() {
        let (mut queue, _receiver) = queue();
        let id = push(&mut queue, "a.mp3");
        let item = queue.item_mut(id).unwrap();
        item.start();
        item.finish(Ok("Bonjour".into()));

        assert!(!item.cancel());
        assert_eq!(item.status, QueueStatus::Done);
    }

    #[test]
    fn partial_text_follows_segment_order() {
        let (mut queue, _receiver) = queue();
        let id = push(&mut queue, "a.mp3");
        let item = queue.item_mut(id).unwrap();
        item.start();

        item.record_progress(Progress::Started { total: 4 });
        assert_eq!((item.segments_done, item.percent), (0, 0));

        // Les segments terminent dans le désordre…
        item.record_progress(Progress::Segment { index: 2, total: 4, text: "trois".into() });
        item.record_progress(Progress::Segment { index: 0, total: 4, text: "un".into() });
        item.record_progress(Progress::Segment { index: 1, total: 4, text: String::new() });

        // …mais le texte est toujours dans l'ordre, sans double espace pour le segment vide
        assert_eq!(item.text, "un trois");
        assert_eq!((item.segments_done, item.percent), (3, 75));
    }

    #[test]
    fn failure_keeps_the_error_for_the_front() {
        let (mut queue, _receiver) = queue();
        let id = push(&mut queue, "a.mp3");
        let item = queue.item_mut(id).unwrap();
        item.start();

        item.finish(Err(AppError::AudioNotFound));

        assert_eq!(item.status, QueueStatus::Failed);
        assert_eq!(item.error.as_ref().unwrap()["key"], "error.history.audio_not_found");
    }

    #[test]
    fn clearing_keeps_pending_and_running_items() {
        let (mut queue, _receiver) = queue();
        let done = push(&mut queue, "a.mp3");
        let running = push(&mut queue, "b.mp3");
        let pending = push(&mut queue, "c.mp3");

        queue.item_mut(done).unwrap().start();
        queue.item_mut(done).unwrap().finish(Ok(String::new()));
        queue.item_mut(running).unwrap().start();

        assert_eq!(queue.remove_finished(), vec![done]);

        let left: Vec<u64> = queue.items.iter().map(|item| item.id).collect();
        assert_eq!(left, vec![running, pending]);
    }

    #[test]
    fn percent_never_divides_by_zero() {
        assert_eq!(percent(0, 0), 0);
        assert_eq!(percent(1, 3), 33);
        assert_eq!(percent(5, 4), 100);
    }

    #[test]
    fn item_is_sent_in_camel_case_without_internal_fields() {
        let (mut queue, _receiver) = queue();
        let id = push(&mut queue, "a.mp3");
        let json = serde_json::to_value(queue.item_mut(id).unwrap().clone()).unwrap();

        assert_eq!(json["fileName"], "a.mp3");
        assert_eq!(json["status"], "pending");
        assert!(json.get("parts").is_none());
        assert!(json.get("cancel").is_none());
    }
}

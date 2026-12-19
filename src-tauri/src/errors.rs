use std::sync::PoisonError;

/// Erreurs renvoyées par les commandes Tauri
///
/// * Les variantes « métier » correspondent chacune à une clé i18n : le compilateur
///   garantit qu'on ne peut pas renvoyer une clé mal orthographiée.
/// * Les variantes « techniques » enveloppent les erreurs des bibliothèques. Grâce à
///   `#[from]`, l'opérateur `?` les convertit tout seul : plus besoin de `map_err`.
///
/// `Display` (généré par `#[error(...)]`) sert aux logs, en français et pour le
/// développeur ; le texte vu par l'utilisateur vient du front, via la clé i18n.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    // --- Métier ---
    #[error("fichier audio introuvable")]
    AudioNotFound,

    #[error("chemin de fichier invalide")]
    InvalidPath,

    /// Transcription supprimée de l'historique entre-temps
    #[error("transcription introuvable")]
    TranscriptionNotFound,

    /// Export en sous-titres d'une transcription sans horodatage (session live)
    #[error("aucun segment horodaté")]
    NoSegments,

    #[error("modèle introuvable")]
    ModelNotFound,

    #[error("le modèle par défaut ne peut pas être supprimé")]
    DeleteDefaultModel,

    #[error("nom de modèle invalide")]
    InvalidModelName,

    #[error("le fichier n'est pas un modèle .bin")]
    InvalidModelExtension,

    #[error("copie du modèle : {0}")]
    ModelCopy(#[source] std::io::Error),

    #[error("un téléchargement est déjà en cours")]
    DownloadBusy,

    #[error("téléchargement annulé")]
    DownloadCancelled,

    #[error("téléchargement incomplet")]
    DownloadIncomplete,

    /// Connexion impossible ou expirée : un problème que l'utilisateur peut régler
    #[error("réseau injoignable : {0}")]
    Network(#[source] reqwest::Error),

    /// Le worker de la file d'attente ne tourne plus (ne devrait jamais arriver)
    #[error("file de transcription arrêtée")]
    QueueStopped,

    #[error("transcription annulée")]
    TranscriptionCancelled,

    #[error("chemin temporaire invalide")]
    InvalidTempPath,

    #[error("durée du fichier illisible")]
    UnreadableDuration,

    /// `String` : la ligne utile de la sortie d'erreur de ffmpeg
    #[error("ffmpeg ne peut pas lire le fichier : {0}")]
    Ffmpeg(String),

    #[error("conversion audio : {0}")]
    Conversion(String),

    /// Variante « struct » : des champs nommés plutôt que positionnels
    #[error("segment {segment} : {detail}")]
    Segment { segment: usize, detail: String },

    // --- Techniques ---
    #[error("base de données : {0}")]
    Database(#[from] rusqlite::Error),

    #[error("entrée/sortie : {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON : {0}")]
    Json(#[from] serde_json::Error),

    #[error("Tauri : {0}")]
    Tauri(#[from] tauri::Error),

    #[error("réglages : {0}")]
    Store(#[from] tauri_plugin_store::Error),

    #[error("mise à jour : {0}")]
    Updater(#[from] tauri_plugin_updater::Error),

    /// Toute autre erreur HTTP (404, réponse invalide…)
    #[error("HTTP : {0}")]
    Http(#[source] reqwest::Error),

    #[error("lecture WAV : {0}")]
    Wav(#[from] hound::Error),

    #[error("Whisper : {0}")]
    Whisper(#[from] whisper_rs::WhisperError),

    #[error("lancement de ffmpeg : {0}")]
    Shell(#[from] tauri_plugin_shell::Error),

    /// Une tâche Tokio a paniqué ou a été annulée
    #[error("tâche interrompue : {0}")]
    Task(#[from] tokio::task::JoinError),

    #[error("verrou empoisonné (un thread a paniqué en le tenant)")]
    LockPoisoned,

    /// Création de l'archive DOCX
    #[error("export : {0}")]
    Export(String),
}

/// `#[from]` ne sait pas gérer un type générique comme `PoisonError<T>` :
/// on écrit la conversion à la main, pour n'importe quel `T`
impl<T> From<PoisonError<T>> for AppError {
    fn from(_: PoisonError<T>) -> Self {
        AppError::LockPoisoned
    }
}

/// Conversion écrite à la main pour TRIER les erreurs réseau : `?` range
/// automatiquement un délai dépassé ou une connexion refusée dans `Network`
/// (message clair pour l'utilisateur), et le reste dans `Http`
impl From<reqwest::Error> for AppError {
    fn from(e: reqwest::Error) -> Self {
        if e.is_timeout() || e.is_connect() {
            AppError::Network(e)
        } else {
            AppError::Http(e)
        }
    }
}

impl AppError {
    /// Clé i18n traduite par le front
    fn key(&self) -> &'static str {
        match self {
            AppError::AudioNotFound => "error.history.audio_not_found",
            AppError::InvalidPath   => "error.audio.path",
            AppError::TranscriptionNotFound => "error.history.not_found",
            AppError::NoSegments            => "error.history.no_segments",

            AppError::ModelNotFound         => "error.model.not_found",
            AppError::DeleteDefaultModel    => "error.model.delete_default",
            AppError::InvalidModelName      => "error.model.invalid_name",
            AppError::InvalidModelExtension => "error.model.invalid_extension",
            AppError::ModelCopy(_)          => "error.model.copy",
            AppError::DownloadBusy          => "error.model.download_busy",
            AppError::DownloadCancelled     => "error.model.download_cancelled",
            AppError::DownloadIncomplete    => "error.model.incomplete",
            AppError::Network(_)            => "error.model.network",

            AppError::QueueStopped           => "error.audio.queue_stopped",
            AppError::TranscriptionCancelled => "error.audio.cancelled",
            AppError::InvalidTempPath        => "error.audio.temp_path",
            AppError::UnreadableDuration     => "error.audio.duration",
            AppError::Ffmpeg(_)              => "error.audio.ffmpeg",
            AppError::Conversion(_)          => "error.audio.conversion",
            AppError::Segment { .. }         => "error.audio.segment",

            AppError::Database(_)
            | AppError::Io(_)
            | AppError::Json(_)
            | AppError::Tauri(_)
            | AppError::Store(_)
            | AppError::Updater(_)
            | AppError::Http(_)
            | AppError::Wav(_)
            | AppError::Whisper(_)
            | AppError::Shell(_)
            | AppError::Task(_)
            | AppError::LockPoisoned
            | AppError::Export(_) => "error.internal",
        }
    }

    /// Détail interpolé dans le message (`{{detail}}` côté i18n)
    fn detail(&self) -> Option<String> {
        match self {
            // Le message i18n se suffit à lui-même
            AppError::AudioNotFound
            | AppError::InvalidPath
            | AppError::TranscriptionNotFound
            | AppError::NoSegments
            | AppError::ModelNotFound
            | AppError::DeleteDefaultModel
            | AppError::InvalidModelName
            | AppError::InvalidModelExtension
            | AppError::DownloadBusy
            | AppError::DownloadCancelled
            | AppError::DownloadIncomplete
            | AppError::Network(_)
            | AppError::QueueStopped
            | AppError::TranscriptionCancelled
            | AppError::InvalidTempPath
            | AppError::UnreadableDuration => None,

            // Le message i18n contient son propre préfixe : seule la cause est utile
            AppError::Ffmpeg(detail)
            | AppError::Conversion(detail)
            | AppError::Segment { detail, .. } => Some(detail.clone()),

            // Le message i18n contient son propre préfixe : seule la cause est utile
            AppError::ModelCopy(e) => Some(e.to_string()),

            // Pour une erreur technique, le détail est le message complet
            _ => Some(self.to_string()),
        }
    }

    /// Numéro du segment en échec (`{{segment}}` côté i18n)
    fn segment(&self) -> Option<usize> {
        match self {
            AppError::Segment { segment, .. } => Some(*segment),
            _ => None,
        }
    }
}

/// Tauri exige que l'erreur d'une commande soit sérialisable.
/// Le front reçoit un objet `{ key, detail?, segment? }` qu'il passe à `translateError`.
impl serde::Serialize for AppError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(serde::Serialize)]
        struct Wire {
            key: &'static str,
            #[serde(skip_serializing_if = "Option::is_none")]
            detail: Option<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            segment: Option<usize>,
        }

        Wire {
            key: self.key(),
            detail: self.detail(),
            segment: self.segment(),
        }.serialize(serializer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn business_error_is_sent_as_its_i18n_key() {
        let json = serde_json::to_value(AppError::AudioNotFound).unwrap();

        assert_eq!(json, serde_json::json!({ "key": "error.history.audio_not_found" }));
    }

    #[test]
    fn technical_error_carries_its_detail() {
        let io = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "accès refusé");
        let json = serde_json::to_value(AppError::from(io)).unwrap();

        assert_eq!(json["key"], "error.internal");
        assert_eq!(json["detail"], "entrée/sortie : accès refusé");
    }

    #[test]
    fn model_copy_detail_is_only_the_cause() {
        let io = std::io::Error::new(std::io::ErrorKind::StorageFull, "disque plein");
        let json = serde_json::to_value(AppError::ModelCopy(io)).unwrap();

        assert_eq!(json["key"], "error.model.copy");
        assert_eq!(json["detail"], "disque plein");
    }

    #[test]
    fn segment_error_sends_its_number_and_detail() {
        let error = AppError::Segment { segment: 3, detail: "Invalid data".into() };

        assert_eq!(
            serde_json::to_value(error).unwrap(),
            serde_json::json!({ "key": "error.audio.segment", "segment": 3, "detail": "Invalid data" }),
        );
    }

    #[test]
    fn question_mark_converts_library_errors() {
        // `?` appelle `From::from` : une io::Error devient une AppError toute seule
        fn read_missing() -> Result<String, AppError> {
            Ok(std::fs::read_to_string("ce/fichier/n/existe/pas")?)
        }

        assert!(matches!(read_missing(), Err(AppError::Io(_))));
    }
}

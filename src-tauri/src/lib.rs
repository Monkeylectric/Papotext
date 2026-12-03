use tauri::Manager;
use std::sync::{Mutex, Arc, atomic};
use rusqlite::Connection;
use whisper_rs::WhisperContext;

/// Déclaration des modules internes
mod audio;
mod history;
mod models;
mod settings;
mod errors;
mod updater;
#[cfg(target_os = "linux")]
mod linux;

/// Modèle Whisper chargé en mémoire, partagé par toutes les transcriptions
///
/// Un `WhisperContext` contient les poids du modèle (la partie lourde, en lecture seule).
/// Chaque transcription crée son propre `WhisperState` (caches et buffers de calcul) à
/// partir de ce contexte : plusieurs états peuvent tourner en parallèle sur un même
/// contexte, le modèle n'est donc chargé qu'UNE fois en RAM
pub struct WhisperEngine {
    pub model_name: String, // Nom du fichier modèle chargé
    pub model_bytes: u64,   // Taille du modèle sur disque (estimation de son empreinte RAM)
    pub ctx: WhisperContext,
}

/// Etat global de l'application
pub struct AppState {
    pub engine: Mutex<Option<Arc<WhisperEngine>>>,  // Modèle chargé (fichiers ET mode live)
    pub db: Mutex<Connection>,                      // Connexion SQLite partagée
    pub is_transcribing: atomic::AtomicBool,        // Une transcription est en cours (voir TranscriptionSlot)
    pub cancel_flag: Mutex<Arc<atomic::AtomicBool>>, // Flag d'annulation du job en cours (un neuf par job)
    pub download: Mutex<Option<models::ActiveDownload>>, // Téléchargement en cours (None = aucun)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // reqwest est compilé sans fournisseur cryptographique (feature `rustls-no-provider`) :
    // on installe `ring` une fois pour tout le processus, avant toute requête HTTPS.
    // L'updater fait de même ; le second `install_default` échoue sans conséquence
    let _ = rustls::crypto::ring::default_provider().install_default();

    tauri::Builder::default()
        .setup(|app| {
            // Initialisation du modèle par défaut
            models::init_default_model(&app.handle())
                .expect("Impossible d'initialiser le modèle par défaut");

            // Initialisation de la base SQLite
            let conn = history::init_database(&app.handle())
                .expect("Impossible d'initialiser la base de données");

            // Injection de l'état global
            app.manage(AppState {
                engine: Mutex::new(None),           // Modèle chargé à la première transcription
                db: Mutex::new(conn),               // Stockage de la connexion SQLite
                is_transcribing: atomic::AtomicBool::new(false), // Aucune transcription en cours
                cancel_flag: Mutex::new(Arc::new(atomic::AtomicBool::new(false))), // Aucune annulation
                download: Mutex::new(None),         // Aucun téléchargement en cours
            });

            // Micro du mode live : désactivé par défaut dans la webview Linux
            #[cfg(target_os = "linux")]
            linux::allow_microphone(app)?;

            Ok(())
        })
        .plugin(tauri_plugin_opener::init()) // Ouverture des fichiers/URLs
        .plugin(tauri_plugin_dialog::init()) // Boîtes de dialogue natives
        .plugin(tauri_plugin_shell::init())  // Exécution de commandes shell
        .plugin(tauri_plugin_store::Builder::default().build()) // Stockage persistant clé/valeur
        .plugin(tauri_plugin_updater::Builder::new().build()) // Détection de mise à jour
        // Commandes exposées au frontend
        .invoke_handler(tauri::generate_handler![
            // Audio
            audio::transcribe_audio,
            audio::transcribe_chunk,
            audio::cancel_transcription,
            // Settings
            settings::get_selected_model,
            settings::set_selected_model,
            settings::get_cpu_usage,
            settings::set_cpu_usage,
            settings::get_transcription_mode,
            settings::set_transcription_mode,
            settings::get_custom_vocabulary,
            settings::set_custom_vocabulary,
            settings::get_total_ram_mb,
            // Models
            models::get_available_models,
            models::download_model,
            models::cancel_download,
            models::get_download_status,
            models::delete_model,
            models::import_local_model,
            // History
            history::save_transcription,
            history::get_transcriptions,
            history::update_transcription,
            history::delete_transcription,
            history::get_audio_path,
            history::export_as_txt,
            history::export_as_srt,
            history::get_history_stats,
            // Updater
            updater::check_update,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
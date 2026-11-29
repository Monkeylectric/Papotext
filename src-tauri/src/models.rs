use tauri::Manager;
use tauri::Emitter;
use tokio::io::AsyncWriteExt;
use std::path::{Path, PathBuf};
use crate::AppState;
use crate::errors::AppError;

/// Fichier en cours d'écriture, supprimé automatiquement s'il n'est pas finalisé
///
/// Un modèle est d'abord écrit sous un nom temporaire (`xxx.bin.part`), puis renommé
/// en `xxx.bin` une fois complet. Sur un même disque, le renommage est atomique : le
/// modèle final existe soit en entier, soit pas du tout, jamais à moitié
///
/// Si on sort de la fonction avant `commit()` (erreur, `?`, panic, ou future
/// abandonnée), `Drop` supprime le fichier partiel : pas de déchet sur le disque
struct PartialFile {
    path: PathBuf,
    committed: bool,
}

impl PartialFile {
    /// Chemin temporaire associé à `dest` : `dest` + `.part`
    fn for_destination(dest: &Path) -> Self {
        let mut name = dest.as_os_str().to_owned();
        name.push(".part");

        Self { path: PathBuf::from(name), committed: false }
    }

    /// Renomme le fichier partiel vers sa destination finale
    ///
    /// Prend `self` par valeur : après `commit()`, le guard est consommé et ne peut
    /// plus être utilisé (c'est le compilateur qui l'empêche, pas une convention)
    fn commit(mut self, dest: &Path) -> std::io::Result<()> {
        // Sur Windows, rename remplace la destination si elle existe déjà
        std::fs::rename(&self.path, dest)?;
        self.committed = true;

        Ok(())
    } // `self` est droppé ici, mais `committed` vaut true : rien n'est supprimé
}

impl Drop for PartialFile {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Copie un fichier de façon atomique (copie vers `.part`, puis renommage)
///
/// Sans cela, une copie interrompue (app fermée pendant la copie de 466 Mo)
/// laisserait un modèle tronqué que `dest.exists()` considérerait comme valide
fn copy_atomically(src: &Path, dest: &Path) -> std::io::Result<()> {
    let partial = PartialFile::for_destination(dest);

    std::fs::copy(src, &partial.path)?;
    partial.commit(dest)
}

/// Un nom de modèle valide : fichier .bin simple, sans chemin
fn is_valid_model_name(name: &str) -> bool {
    !name.is_empty()
        && name.ends_with(".bin")
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
}

/// Récupération du dossier local des modèles
/// 
/// # Arguments
/// * `app` - Handle Tauri
///
/// # Returns
/// Le chemin du dossier où sont stockés les modèles
/// 
/// # Example
/// * Windows : AppData/Local/<app>/models
/// * Linux : ~/.local/share/<app>/models
/// * macOS : ~/Library/Application Support/<app>/models
///
/// # Errors
/// * Si la récupération du chemin échoue
/// * Si la création du dossier échoue
pub fn get_models_dir(app: &tauri::AppHandle) -> Result<std::path::PathBuf, AppError> {
    // Récupère le dossier local de l'application
    let dir = app
        .path()
        .app_local_data_dir()?
        .join("models");

    // Crée le dossier s'il n'existe pas
    std::fs::create_dir_all(&dir)?;

    Ok(dir)
}

/// Initialisation du modèle Whisper par défaut
/// 
/// Au premier lancement de l'application,
/// copie automatiquement un modèle embarqué
/// dans le dossier local
/// 
/// # Arguments
/// * `app` - Handle Tauri
///
/// # Errors
/// * Si la récupération du chemin échoue
/// * Si la copie du modèle échoue
pub fn init_default_model(app: &tauri::AppHandle) -> Result<(), AppError> {
    // Dossier local des modèles
    let models_dir = get_models_dir(app)?;
    // Chemin final du modèle par défaut
    let dest = models_dir.join("ggml-small.bin");

    // Copier seulement si le modèle n'existe pas déjà
    if !dest.exists() {
        // Chemin du modèle embarqué
        let src = app
            .path()
            .resource_dir()?
            .join("models")
            .join("ggml-small.bin");

        // Copie du modèle (atomique : une copie interrompue ne laisse pas de modèle tronqué)
        copy_atomically(&src, &dest)
            .map_err(AppError::ModelCopy)?;
    }

    Ok(())
}

/// Liste des modèles disponibles
/// 
/// # Arguments
/// * `app` - Handle Tauri
/// 
/// # Returns
/// Tous les fichiers .bin présents dans le dossier models
///
/// # Errors
/// * Si le parcours des fichiers du dossier échoue
/// * Si la copie du modèle échoue
#[tauri::command]
pub fn get_available_models(app: tauri::AppHandle) -> Result<Vec<String>, AppError> {
    let models_dir = get_models_dir(&app)?;
    
    // Tableau des noms de modèles
    let mut models = Vec::new();

    // Parcours les fichiers du dossier
    for entry in std::fs::read_dir(&models_dir)?
    {
        let entry = entry?;
        let path = entry.path();

        // Filtre uniquement les fichiers .bin
        if path.extension().and_then(|e| e.to_str()) == Some("bin") {
            // Récupère le nom du fichier
            if let Some(filename) = path.file_name().and_then(|n| n.to_str()) {
                models.push(filename.to_string());
            }
        }
    }

    Ok(models)
}

/// Téléchargement en cours, rangé dans l'état global
///
/// Il vit dans `AppState` et non dans la page Paramètres : quitter la page ne perd
/// donc rien, et `get_download_status` permet à la page de se resynchroniser au retour
pub struct ActiveDownload {
    model_name: String,
    progress: u32,
    /// Émetteur du signal d'annulation ; `None` une fois l'annulation demandée
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
}

/// Ce que le front reçoit de `get_download_status` (sans l'émetteur, qui n'est pas
/// sérialisable et ne regarde que le backend)
#[derive(serde::Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DownloadStatus {
    model_name: String,
    progress: u32,
    cancelling: bool,
}

impl ActiveDownload {
    fn status(&self) -> DownloadStatus {
        DownloadStatus {
            model_name: self.model_name.clone(),
            progress: self.progress,
            cancelling: self.cancel.is_none(),
        }
    }
}

/// Libère l'emplacement « téléchargement en cours » de l'état global quand il est droppé
///
/// Ainsi, quelle que soit l'issue (succès, erreur, annulation), un nouveau téléchargement
/// peut démarrer ensuite. C'est encore le même principe RAII que `TempFiles` et `PartialFile`.
///
/// Le `Drop` prévient aussi le front (`download_ended`) : la page Paramètres remet son
/// interface à zéro même si ce n'est pas elle qui a lancé le téléchargement
/// (cas où l'utilisateur a quitté la page puis y est revenu)
struct DownloadSlot {
    app: tauri::AppHandle,
}

impl Drop for DownloadSlot {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.app.state::<AppState>().download.lock() {
            *slot = None;
        }

        // Après avoir vidé l'emplacement : un `get_download_status` lancé en réaction
        // à l'événement voit bien qu'il n'y a plus rien en cours
        let _ = self.app.emit("download_ended", ());
    }
}

/// Téléchargement d'un modèle
///
/// Télécharge un modèle Whisper depuis HuggingFace
/// Un seul téléchargement à la fois, annulable avec `cancel_download`
///
/// # Arguments
/// * `app`        - Handle Tauri
/// * `state`      - État global de l'application
/// * `model_name` - Nom du modèle à télécharger
///
/// # Errors
/// * `error.model.download_busy` si un téléchargement est déjà en cours
/// * `error.model.download_cancelled` si l'utilisateur annule
/// * Si le téléchargement du modèle échoue
#[tauri::command]
pub async fn download_model(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    model_name: String
) -> Result<(), AppError> {
    if !is_valid_model_name(&model_name) {
        return Err(AppError::InvalidModelName);
    }

    // Canal « oneshot » : un message, une seule fois. L'émetteur (`Sender`) est rangé
    // dans l'état global pour que `cancel_download` puisse s'en servir, le récepteur
    // reste ici et sera surveillé pendant tout le téléchargement
    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();

    {
        let mut slot = state.download.lock()?;
        if slot.is_some() {
            return Err(AppError::DownloadBusy);
        }
        *slot = Some(ActiveDownload {
            model_name: model_name.clone(),
            progress: 0,
            cancel: Some(cancel_tx),
        });
    } // verrou relâché avant tout `.await`

    // À partir d'ici, l'emplacement sera libéré à la sortie, quoi qu'il arrive
    let _slot = DownloadSlot { app: app.clone() };

    // `_slot` est droppé à la sortie, quelle qu'elle soit : il émet `download_ended`
    download_to_disk(&app, &model_name, cancel_rx).await
}

/// Annule le téléchargement en cours (sans effet s'il n'y en a pas)
#[tauri::command]
pub fn cancel_download(state: tauri::State<'_, AppState>) {
    if let Ok(mut slot) = state.download.lock() {
        // `as_mut()` : &mut Option<ActiveDownload> → Option<&mut ActiveDownload>.
        // `and_then` + `take()` sortent l'émetteur (qui devient None) : un seul envoi possible,
        // et l'emplacement, lui, reste occupé jusqu'à la vraie fin du téléchargement
        if let Some(cancel_tx) = slot.as_mut().and_then(|download| download.cancel.take()) {
            let _ = cancel_tx.send(());
        }
    }
}

/// État du téléchargement en cours, ou `None` s'il n'y en a pas
///
/// Appelé par la page Paramètres à son affichage, pour retrouver la progression
/// d'un téléchargement lancé avant d'avoir quitté la page
#[tauri::command]
pub fn get_download_status(state: tauri::State<'_, AppState>) -> Result<Option<DownloadStatus>, AppError> {
    Ok(state.download.lock()?.as_ref().map(ActiveDownload::status))
}

/// Corps du téléchargement : réseau → `.part` → renommage
///
/// # Arguments
/// * `app`        - Handle Tauri
/// * `model_name` - Nom du modèle (déjà validé)
/// * `cancel_rx`  - Récepteur du signal d'annulation
async fn download_to_disk(
    app: &tauri::AppHandle,
    model_name: &str,
    mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
) -> Result<(), AppError> {
    // Construction de l'URL de téléchargement
    let url = format!(
        "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{}",
        model_name
    );

    // Chemin de destination local
    let dest_path = get_models_dir(app)?
        .join(model_name);

    // Sans délai, une connexion « figée » (Wi-Fi coupé sans que le système le signale)
    // pourrait attendre indéfiniment. `read_timeout` s'applique à CHAQUE lecture :
    // un gros modèle peut prendre 20 minutes, tant que des données arrivent
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(30))
        .build()?;

    // `select!` attend plusieurs futures en même temps et garde la première qui finit.
    // `&mut cancel_rx` : on prête le récepteur, pour pouvoir le surveiller à nouveau ensuite
    let mut response = tokio::select! {
        // `?` trie l'erreur réseau (voir `From<reqwest::Error>` dans errors.rs)
        response = client.get(&url).send() => response?.error_for_status()?,
        _ = &mut cancel_rx => return Err(AppError::DownloadCancelled),
    };

    // Taille totale du fichier
    let total_size = response
        .content_length()
        .unwrap_or(0);

    // Écriture dans `<modèle>.bin.part` : tant qu'il n'est pas renommé, le modèle
    // n'apparaît pas dans la liste (get_available_models ne garde que les `.bin`)
    let partial = PartialFile::for_destination(&dest_path);

    // `tokio::fs` plutôt que `std::fs` : on est dans une fonction async, une écriture
    // disque bloquante gèlerait un thread du runtime pendant chaque chunk
    let mut file = tokio::fs::File::create(&partial.path)
        .await?;

    // Nombre total d'octets téléchargés
    let mut downloaded: u64 = 0;
    // Dernier pourcentage envoyé au frontend
    let mut last_progress: Option<u32> = None;

    // Bloc async : `?` et `return` y sortent du bloc, pas de la fonction. On peut donc
    // toujours fermer proprement le fichier juste après, quelle que soit l'issue
    let outcome: Result<(), AppError> = async {
        loop {
            // Prochain morceau OU annulation, selon ce qui arrive en premier
            let chunk = tokio::select! {
                chunk = response.chunk() => chunk?,
                _ = &mut cancel_rx => return Err(AppError::DownloadCancelled),
            };

            // None = fin du flux
            let Some(chunk) = chunk else { break };

            // Ecriture du chunk sur le disque
            file.write_all(&chunk)
                .await?;

            // Mise à jour de la progression
            downloaded += chunk.len() as u64;

            // Calcul du pourcentage
            let progress = if total_size > 0 {
                (downloaded as f64 / total_size as f64 * 100.0) as u32
            } else {
                0
            };

            // Un événement par pourcent, et non par chunk : un modèle de 3 Go arrive en
            // centaines de milliers de chunks, autant d'événements IPC et de rendus React
            if last_progress != Some(progress) {
                last_progress = Some(progress);

                // Mémorisé dans l'état global pour `get_download_status`. Le verrou n'est
                // tenu que le temps de l'affectation : aucun `.await` pendant ce temps
                if let Some(download) = app.state::<AppState>().download.lock()?.as_mut() {
                    download.progress = progress;
                }

                app.emit("download_progress", progress)?;
            }
        }

        // Vide les tampons et force l'écriture sur le disque avant de renommer
        Ok(file.sync_all().await?)
    }.await;

    // `tokio::fs::File` écrit en arrière-plan : `write_all` peut rendre la main alors
    // qu'une écriture est encore en cours. `flush()` attend qu'elle soit finie, pour
    // que le fichier soit réellement fermé au `drop` (Windows refuse de supprimer ou
    // de renommer un fichier encore ouvert)
    let _ = file.flush().await;
    drop(file);

    // Erreur ou annulation : on sort, `partial` est droppé et le .part supprimé
    outcome?;

    // La connexion peut se fermer « proprement » avant la fin : on vérifie la taille
    if total_size > 0 && downloaded != total_size {
        return Err(AppError::DownloadIncomplete);
    }

    // Le modèle complet devient visible d'un seul coup
    partial.commit(&dest_path)?;

    Ok(())
}

/// Suppression d'un modèle
/// 
/// # Arguments
/// * `app`        - Handle Tauri
/// * `model_name` - Nom du modèle à téléchargé
///
/// # Errors
/// Si la suppression du modèle échoue
#[tauri::command]
pub fn delete_model(
    app: tauri::AppHandle, 
    model_name: String
) -> Result<(), AppError> {
    // Protection du modèle par défaut
    if model_name == "ggml-small.bin" {
        return Err(AppError::DeleteDefaultModel);
    }

    if !is_valid_model_name(&model_name) {
        return Err(AppError::InvalidModelName);
    }

    let model_path = get_models_dir(&app)?.join(&model_name);

    // Vérifie que le fichier existe
    if !model_path.exists() {
        return Err(AppError::ModelNotFound);
    }

    // Suppression du fichier
    std::fs::remove_file(&model_path)?;

    Ok(())
}

/// Importe un modèle local dans le dossier des modèles de l'application
/// 
/// Copie un fichier .bin choisi par l'utilisateur (n'importe où sur le disque)
/// vers le dossier des modèles de l'app, pour qu'il reste disponible
/// après redémarrage sans dépendre du chemin d'origine
/// 
/// # Arguments
/// * `app`         - Handle Tauri
/// * `source_path` - Chemin complet du fichier .bin sélectionné par l'utilisateur
///
/// # Returns
/// Le nom du fichier copié (à réutiliser avec `set_selected_model`)
///
/// # Errors
/// * Si le fichier n'a pas l'extension .bin
/// * Si la copie échoue
#[tauri::command]
pub fn import_local_model(
    app: tauri::AppHandle,
    source_path: String,
) -> Result<String, AppError> {
    let source = std::path::PathBuf::from(&source_path);

    if source.extension().and_then(|e| e.to_str()) != Some("bin") {
        return Err(AppError::InvalidModelExtension);
    }

    let filename = source
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(AppError::InvalidPath)?
        .to_string();

    let dest = get_models_dir(&app)?.join(&filename);

    // Évite de recopier si le fichier est déjà présent
    if !dest.exists() {
        copy_atomically(&source, &dest)
            .map_err(AppError::ModelCopy)?;
    }

    Ok(filename)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_reports_cancelling_once_the_sender_is_taken() {
        let (tx, _rx) = tokio::sync::oneshot::channel();
        let mut download = ActiveDownload { model_name: "ggml-tiny.bin".into(), progress: 42, cancel: Some(tx) };

        assert!(!download.status().cancelling);

        download.cancel.take();
        assert_eq!(download.status(), DownloadStatus {
            model_name: "ggml-tiny.bin".into(),
            progress: 42,
            cancelling: true,
        });
    }

    #[test]
    fn status_is_sent_in_camel_case() {
        let (tx, _rx) = tokio::sync::oneshot::channel();
        let download = ActiveDownload { model_name: "ggml-tiny.bin".into(), progress: 7, cancel: Some(tx) };

        assert_eq!(
            serde_json::to_value(download.status()).unwrap(),
            serde_json::json!({ "modelName": "ggml-tiny.bin", "progress": 7, "cancelling": false }),
        );
    }

    /// Chemin unique dans le dossier temporaire, pour que les tests ne se marchent pas dessus
    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("papotext_test_{}_{}", std::process::id(), name))
    }

    #[test]
    fn partial_file_is_removed_when_not_committed() {
        let dest = temp_path("abandon.bin");
        let partial = PartialFile::for_destination(&dest);
        std::fs::write(&partial.path, b"moitie de modele").unwrap();
        let part_path = partial.path.clone();

        drop(partial); // simule une erreur : on sort sans commit()

        assert!(!part_path.exists(), "le .part doit etre supprime");
        assert!(!dest.exists(), "aucun modele ne doit apparaitre");
    }

    #[test]
    fn partial_file_is_renamed_on_commit() {
        let dest = temp_path("complet.bin");
        let partial = PartialFile::for_destination(&dest);
        let part_path = partial.path.clone();
        std::fs::write(&part_path, b"modele complet").unwrap();

        partial.commit(&dest).unwrap();

        assert!(!part_path.exists(), "le .part doit avoir disparu");
        assert_eq!(std::fs::read(&dest).unwrap(), b"modele complet");

        std::fs::remove_file(&dest).unwrap();
    }
}

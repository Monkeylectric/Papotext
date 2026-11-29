use tauri::Manager;
use rusqlite::Connection;
use crate::AppState;
use crate::audio::Segment;
use crate::errors::err;

/// Nombre de transcriptions par page
const PAGE_SIZE: i64 = 20;

/// Structure de la transcription
#[derive(serde::Serialize)]
pub struct Transcription {
    id: i64,            // ID unique auto-incrémenté SQLite
    filename: String,   // Nom du fichier audio transcrit
    audio_path: Option<String>, // Chemin du fichier audio
    text: String,       // Texte complet de la transcription
    model: String,      // Texte complet de la transcription
    segments: Option<String>, // Segments des transcriptions (timestamps + texte)
    created_at: String, // Date/heure de création
}

/// Structure de la réponse paginée
#[derive(serde::Serialize)]
pub struct TranscriptionPage {
    items: Vec<Transcription>, // Transcriptions de la page courante
    total: i64,                // Nombre total de transcriptions
    page: i64,                 // Page courante (base 1)
    page_size: i64,            // Nombre d'éléments par page
}

/// Structure des statistiques de l'historique
#[derive(serde::Serialize)]
pub struct HistoryStats {
    pub total: i64,
    pub top_model: Option<String>,
    pub latest_filename: Option<String>,
}

/// Initialisation de la base SQLite
/// 
/// # Arguments
/// * `app` - Handle Tauri
///
/// # Returns
/// La connexion à la base de données locale
///
/// # Errors
/// * Si le chemin vers la bdd est introuvable
/// * Si l'ouverture de la bdd échoue
/// * Si la création de la table échoue
pub fn init_database(app: &tauri::AppHandle) -> Result<Connection, String> {
    // Chemin de la base SQLite
    let db_path = app
        .path()
        .app_local_data_dir()
        .map_err(|e| e.to_string())?
        .join("transcriptions.db");

    // Ouverture de la connexion SQLite
    let conn = Connection::open(&db_path)
        .map_err(|e| e.to_string())?;

    // Création de la table si elle n'existe pas
    // conn.execute_batch("
    //     CREATE TABLE IF NOT EXISTS transcriptions (
    //         id          INTEGER PRIMARY KEY AUTOINCREMENT,
    //         filename    TEXT NOT NULL,
    //         text        TEXT NOT NULL,
    //         model       TEXT NOT NULL,
    //         created_at  TEXT NOT NULL
    //     );
    // ").map_err(|e| e.to_string())?;
    conn.execute_batch("
        CREATE TABLE IF NOT EXISTS transcriptions (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            filename    TEXT NOT NULL,
            text        TEXT NOT NULL,
            model       TEXT NOT NULL,
            created_at  TEXT NOT NULL,
            segments    TEXT
        );
    ").map_err(|e| e.to_string())?;

    // Migration: ajoute les colonnes si elles n'existent pas encore
    let _ = conn.execute_batch("ALTER TABLE transcriptions ADD COLUMN segments TEXT;");
    let _ = conn.execute_batch("ALTER TABLE transcriptions ADD COLUMN audio_path TEXT;");

    Ok(conn)
}

/// Sauvegarde d'une transcription
/// 
/// # Arguments
/// * `state`    - État global de l'application
/// * `filename` - Nom du fichier audio
/// * `text`     - Texte transcrit
/// * `model`    - Modèle utilisé
///
/// # Errors
/// * Si le verouillage de la connexion échoue
/// * Si l'insertion en bdd échoue
#[tauri::command]
pub fn save_transcription(
    state: tauri::State<AppState>,
    filename: String,
    audio_path: String,
    text: String,
    model: String,
    segments: Option<String>,
) -> Result<(), String> {
    // Verrouillage de la connexion
    let db = state.db.lock()
        .map_err(|e| e.to_string())?;

    // Génération du timestamp
    let now = chrono::Local::now()
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();

    // Insertion SQL
    db.execute(
        "INSERT INTO transcriptions (filename, audio_path, text, model, created_at, segments) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![filename, audio_path, text, model, now, segments],
    ).map_err(|e| e.to_string())?;

    Ok(())
}

/// Récupération de l'historique
/// 
/// # Arguments
/// * `state` - État global de l'application
/// * `page`  - Numéro de page demandé (base 1)
/// 
/// # Returns
/// Une page de transcriptions avec le total général
///
/// # Errors
/// * Si le verouillage de la connexion échoue
/// * Si la préparation de la requête échoue
/// * si l'exécution de la requête échoue
#[tauri::command]
pub fn get_transcriptions(
    state: tauri::State<AppState>,
    page: i64,
    query: Option<String>,
) -> Result<TranscriptionPage, String> {
    let db = state.db.lock()
        .map_err(|e| e.to_string())?;

    // Une page minimum
    let page = page.max(1);
    let offset = (page - 1) * PAGE_SIZE;

    // Le filtre est écrit UNE seule fois et partagé par les deux requêtes : le COUNT
    // et la liste ne peuvent plus diverger (c'était l'origine du bug, un ESCAPE oublié
    // dans une seule des deux copies). `ESCAPE` s'applique à chaque LIKE séparément
    const SEARCH_FILTER: &str = "WHERE filename LIKE ?1 ESCAPE '\\' OR text LIKE ?1 ESCAPE '\\'";

    let (count_sql, items_sql) = match &query {
        Some(_) => (
            format!("SELECT COUNT(*) FROM transcriptions {SEARCH_FILTER}"),
            format!(
                "SELECT id, filename, audio_path, text, model, created_at, segments
                FROM transcriptions {SEARCH_FILTER}
                ORDER BY created_at DESC, id DESC LIMIT ?2 OFFSET ?3"
            ),
        ),
        None => (
            "SELECT COUNT(*) FROM transcriptions".to_string(),
            "SELECT id, filename, audio_path, text, model, created_at, segments
            FROM transcriptions ORDER BY created_at DESC, id DESC LIMIT ?1 OFFSET ?2".to_string(),
        ),
    };

    let pattern = query.as_deref().map(|q| {
        let escaped = q
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        format!("%{}%", escaped)
    });

    // Nombre total de transcriptions
    let total: i64 = match &pattern {
        Some(p) => db.query_row(&count_sql, rusqlite::params![p], |row| row.get(0)),
        None    => db.query_row(&count_sql, [], |row| row.get(0)),
    }.map_err(|e| e.to_string())?;

    // Requête paginée
    let mut stmt = db.prepare(&items_sql).map_err(|e| e.to_string())?;

    // Exécution de la requête
    let mapper = |row: &rusqlite::Row| {
        Ok(Transcription {
            id: row.get(0)?,
            filename: row.get(1)?,
            audio_path: row.get(2)?,
            text: row.get(3)?,
            model: row.get(4)?,
            created_at: row.get(5)?,
            segments: row.get(6)?,
        })
    };

    let items: Vec<Transcription> = match &pattern {
        Some(p) => stmt.query_map(rusqlite::params![p, PAGE_SIZE, offset], mapper),
        None    => stmt.query_map(rusqlite::params![PAGE_SIZE, offset], mapper),
    }.map_err(|e| e.to_string())?
    .filter_map(|r| r.ok())
    .collect();

    Ok(TranscriptionPage {
        items,
        total,
        page,
        page_size: PAGE_SIZE,
    })
}

/// Mise à jour du texte d'une transcription
///
/// Les segments horodatés sont recalés sur le nouveau texte (voir `realign_segments`)
/// au lieu d'être effacés : la lecture synchronisée et l'export SRT restent disponibles.
///
/// # Arguments
/// * `state` - État global de l'application
/// * `id`    - Identifiant de la transcription à modifier
/// * `text`  - Nouveau texte
///
/// # Returns
/// Les segments recalés en JSON, ou `None` si la transcription n'en avait pas
///
/// # Errors
/// * Si le verouillage de la connexion échoue
/// * Si la lecture ou la mise à jour échoue
#[tauri::command]
pub fn update_transcription(
    state: tauri::State<AppState>,
    id: i64,
    text: String,
) -> Result<Option<String>, String> {
    // Le verrou est gardé pour la lecture ET l'écriture : aucune autre commande
    // ne peut modifier la ligne entre les deux
    let db = state.db.lock()
        .map_err(|e| e.to_string())?;

    let old_segments: Option<String> = db.query_row(
        "SELECT segments FROM transcriptions WHERE id = ?1",
        rusqlite::params![id],
        |row| row.get(0),
    ).map_err(|e| e.to_string())?;

    // Pas de segments (transcription live) ou JSON illisible : on n'en invente pas
    let segments = old_segments
        .and_then(|json| serde_json::from_str::<Vec<Segment>>(&json).ok())
        .map(|segs| realign_segments(&segs, &text))
        .and_then(|segs| serde_json::to_string(&segs).ok());

    db.execute(
        "UPDATE transcriptions SET text = ?1, segments = ?2 WHERE id = ?3",
        rusqlite::params![text, segments, id],
    ).map_err(|e| e.to_string())?;

    Ok(segments)
}

/// Recale les segments horodatés sur un texte modifié par l'utilisateur
///
/// Compare mot à mot l'ancien texte (la suite des mots des segments) et le nouveau,
/// avec l'algorithme de diff de Myers (celui de `git diff`) :
/// * un mot inchangé reste dans son segment ;
/// * un mot remplacé prend le segment du mot qu'il remplace ;
/// * un mot ajouté rejoint le segment du mot qui le précède ;
/// * un segment dont tous les mots ont été supprimés disparaît.
///
/// Les horodatages (`t0`, `t1`) ne changent jamais : seul le texte est redistribué.
pub(crate) fn realign_segments(segments: &[Segment], new_text: &str) -> Vec<Segment> {
    use similar::{capture_diff_slices, Algorithm, DiffOp};

    // Mots de l'ancien texte, et en parallèle le segment de chacun
    let (old_words, owner): (Vec<&str>, Vec<usize>) = segments
        .iter()
        .enumerate()
        .flat_map(|(i, seg)| seg.text.split_whitespace().map(move |w| (w, i)))
        .unzip();

    let new_words: Vec<&str> = new_text.split_whitespace().collect();

    // Segment attribué à chaque nouveau mot (rempli par le diff ci-dessous)
    let mut target = vec![0; new_words.len()];

    for op in capture_diff_slices(Algorithm::Myers, &old_words, &new_words) {
        match op {
            DiffOp::Equal { old_index, new_index, len } => {
                for k in 0..len {
                    target[new_index + k] = owner[old_index + k];
                }
            }
            DiffOp::Replace { old_index, old_len, new_index, new_len } => {
                // Répartit les nouveaux mots sur les segments des mots remplacés
                for k in 0..new_len {
                    target[new_index + k] = owner[old_index + k * old_len / new_len];
                }
            }
            DiffOp::Insert { old_index, new_index, new_len } => {
                // Rattaché au mot qui précède ; en tout début de texte, au premier segment
                let seg = old_index.checked_sub(1).map_or(0, |i| owner[i]);
                target[new_index..new_index + new_len].fill(seg);
            }
            DiffOp::Delete { .. } => {}
        }
    }

    // Reconstruit le texte de chaque segment (espace initial, comme Whisper)
    let mut texts = vec![String::new(); segments.len()];
    for (word, &seg) in new_words.iter().zip(&target) {
        texts[seg].push(' ');
        texts[seg].push_str(word);
    }

    segments
        .iter()
        .zip(texts)
        .filter(|(_, text)| !text.is_empty())
        .map(|(seg, text)| Segment { t0: seg.t0, t1: seg.t1, text })
        .collect()
}

/// Suppression d'une transcription
/// 
/// Supprime une entrée de l'historique par son ID
/// 
/// # Arguments
/// * `state` - État global de l'application
/// * `id`    - Identifiant de la transcription à supprimer
///
/// # Errors
/// * Si le verouillage de la connexion échoue
/// * si la suppression de la transcription échoue
#[tauri::command]
pub fn delete_transcription(
    state: tauri::State<AppState>, 
    id: i64
) -> Result<(), String> {
    let db = state.db.lock()
        .map_err(|e| e.to_string())?;

    db.execute(
        "DELETE FROM transcriptions WHERE id = ?1",
        rusqlite::params![id],
    ).map_err(|e| e.to_string())?;

    Ok(())
}

/// Prépare la lecture de l'audio d'une transcription
///
/// Le front ne fournit qu'un identifiant : le chemin vient de la base de données,
/// jamais du front. Seul ce fichier est ensuite ouvert au protocole asset, que la
/// webview lit en streaming (requêtes Range), sans tout charger en mémoire.
///
/// # Arguments
/// * `app`   - Handle Tauri
/// * `state` - État global (base de données)
/// * `id`    - Identifiant de la transcription
///
/// # Errors
/// * Si la transcription n'a pas d'audio, ou si le fichier a été déplacé ou supprimé
#[tauri::command]
pub fn get_audio_path(
    app: tauri::AppHandle,
    state: tauri::State<AppState>,
    id: i64,
) -> Result<String, String> {
    let audio_path: Option<String> = {
        let db = state.db.lock()
            .map_err(|e| e.to_string())?;

        db.query_row(
            "SELECT audio_path FROM transcriptions WHERE id = ?1",
            rusqlite::params![id],
            |row| row.get(0),
        ).map_err(|_| err("error.history.audio_not_found"))?
    }; // verrou relâché ici, avant les accès disque

    let path = audio_path
        .filter(|p| std::path::Path::new(p).is_file())
        .ok_or_else(|| err("error.history.audio_not_found"))?;

    // Autorise ce fichier, et uniquement lui, dans la portée du protocole asset
    app.asset_protocol_scope()
        .allow_file(&path)
        .map_err(|e| e.to_string())?;

    Ok(path)
}

/// Export en fichier .txt
///
/// # Arguments
/// * `app`      - Handle Tauri
/// * `text`     - Texte de la transcription
/// * `filename` - Nom suggéré pour le fichier
///
/// # Errors
/// * Si la boîte de dialogue échoue
/// * Si l'écriture du fichier échoue
#[tauri::command]
pub async fn export_as_txt(
    app: tauri::AppHandle,
    text: String,
    filename: String,
) -> Result<(), String> {
    use tauri_plugin_dialog::DialogExt;

    // Nom suggéré = nom du fichier audio sans extension + .txt
    let suggested = std::path::Path::new(&filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("transcription")
        .to_string() + ".txt";

    let path = app.dialog()
        .file()
        .set_file_name(&suggested)
        .add_filter("Fichier texte", &["txt"])
        .blocking_save_file();

    if let Some(path) = path {
        let path = path.into_path().map_err(|e| e.to_string())?;

        std::fs::write(&path, &text)
            .map_err(|e| e.to_string())?;
    }

    Ok(())
}

/// Export en fichier .srt
///
/// # Arguments
/// * `app`      - Handle Tauri
/// * `segments` - JSON des segments avec t0, t1, text
/// * `filename` - Nom suggéré pour le fichier
///
/// # Errors
/// * Si le parsing JSON échoue
/// * Si la boîte de dialogue échoue
/// * Si l'écriture du fichier échoue
#[tauri::command]
pub async fn export_as_srt(
    app: tauri::AppHandle,
    segments: String,
    filename: String,
) -> Result<(), String> {
    use tauri_plugin_dialog::DialogExt;

    #[derive(serde::Deserialize)]
    struct Seg { t0: i64, t1: i64, text: String }

    let segs: Vec<Seg> = serde_json::from_str(&segments)
        .map_err(|e| e.to_string())?;

    // Génération du contenu SRT
    let mut srt = String::new();
    for (i, seg) in segs.iter().enumerate() {
        srt.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            i + 1,
            cs_to_srt(seg.t0),
            cs_to_srt(seg.t1),
            seg.text.trim(),
        ));
    }

    let suggested = std::path::Path::new(&filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("transcription")
        .to_string() + ".srt";

    let path = app.dialog()
        .file()
        .set_file_name(&suggested)
        .add_filter("Sous-titres SRT", &["srt"])
        .blocking_save_file();

    if let Some(path) = path {
        let path = path.into_path().map_err(|e| e.to_string())?;
        
        std::fs::write(&path, &srt)
            .map_err(|e| e.to_string())?;
    }

    Ok(())
}

/// Récuperation des statistiques des transcriptions
///
/// # Arguments
/// * `state` - État global de l'application
/// 
/// # Returns
/// Les statistiques des transcriptions
///
/// # Errors
/// * Si le verouillage de la connexion échoue
/// * Si la requête sqlite échoue
#[tauri::command]
pub fn get_history_stats(state: tauri::State<AppState>) -> Result<HistoryStats, String> {
    let db = state.db.lock().map_err(|e| e.to_string())?;

    let total: i64 = db.query_row(
        "SELECT COUNT(*) FROM transcriptions", [], |row| row.get(0)
    ).map_err(|e| e.to_string())?;

    let top_model: Option<String> = db.query_row(
        "SELECT model FROM transcriptions GROUP BY model ORDER BY COUNT(*) DESC LIMIT 1",
        [], |row| row.get(0)
    ).ok();

    let latest_filename: Option<String> = db.query_row(
        "SELECT filename FROM transcriptions ORDER BY created_at DESC LIMIT 1",
        [], |row| row.get(0)
    ).ok();

    Ok(HistoryStats { total, top_model, latest_filename })
}

/// Conversion des centisecondes en timestamp SRT (HH:MM:SS,mmm)
fn cs_to_srt(cs: i64) -> String {
    let total_ms = cs * 10;
    let ms       = total_ms % 1000;
    let s        = (total_ms / 1000) % 60;
    let m        = (total_ms / 60000) % 60;
    let h        = total_ms / 3600000;

    format!("{:02}:{:02}:{:02},{:03}", h, m, s, ms)
}


#[cfg(test)]
mod tests {
    use super::*;

    fn seg(t0: i64, t1: i64, text: &str) -> Segment {
        Segment { t0, t1, text: text.to_string() }
    }

    /// Les trois segments utilisés par la plupart des tests
    fn sample() -> Vec<Segment> {
        vec![
            seg(0,   200, " Bonjour à tous."),
            seg(200, 450, " Aujourd'hui on parle de Rust."),
            seg(450, 700, " Merci de votre attention."),
        ]
    }

    fn texts(segs: &[Segment]) -> Vec<&str> {
        segs.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn unchanged_text_keeps_segments() {
        let segs = sample();
        let text = "Bonjour à tous. Aujourd'hui on parle de Rust. Merci de votre attention.";

        assert_eq!(realign_segments(&segs, text), segs);
    }

    #[test]
    fn corrected_word_stays_in_its_segment() {
        let text = "Bonjour à tous. Aujourd'hui on parle du langage Rust. Merci de votre attention.";
        let out = realign_segments(&sample(), text);

        assert_eq!(texts(&out), [
            " Bonjour à tous.",
            " Aujourd'hui on parle du langage Rust.",
            " Merci de votre attention.",
        ]);
        // Les horodatages ne bougent jamais
        assert_eq!(out[1].t0, 200);
        assert_eq!(out[1].t1, 450);
    }

    #[test]
    fn words_added_at_the_start_go_to_the_first_segment() {
        let text = "Alors, Bonjour à tous. Aujourd'hui on parle de Rust. Merci de votre attention.";
        let out = realign_segments(&sample(), text);

        assert_eq!(out[0].text, " Alors, Bonjour à tous.");
    }

    #[test]
    fn fully_deleted_segment_is_removed() {
        let text = "Bonjour à tous. Merci de votre attention.";
        let out = realign_segments(&sample(), text);

        assert_eq!(out, vec![
            seg(0,   200, " Bonjour à tous."),
            seg(450, 700, " Merci de votre attention."),
        ]);
    }

    #[test]
    fn line_breaks_and_extra_spaces_are_ignored() {
        let text = "Bonjour à tous.\n\nAujourd'hui  on parle de Rust.\nMerci de votre attention.";

        assert_eq!(realign_segments(&sample(), text), sample());
    }

    #[test]
    fn empty_text_removes_every_segment() {
        assert!(realign_segments(&sample(), "   ").is_empty());
    }
}

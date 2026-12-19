use tauri::Manager;
use rusqlite::Connection;
use crate::AppState;
use crate::audio::Segment;
use crate::errors::AppError;

/// Nombre de transcriptions par page
const PAGE_SIZE: i64 = 20;

/// Début et fin d'un mot trouvé, dans `snippet` et `filename_match`
///
/// Des caractères de la « zone à usage privé » d'Unicode (U+E000 et U+E001), qui
/// n'apparaissent jamais dans un texte normal. On évite ainsi des balises HTML comme
/// `<mark>` : le front devrait les injecter telles quelles dans la page, et un texte
/// transcrit contenant du HTML pourrait alors s'y glisser. Le front découpe sur ces
/// marqueurs et crée lui-même les éléments React, qui échappent tout le reste
const MATCH_START: &str = "\u{E000}";
const MATCH_END: &str = "\u{E001}";

/// Structure de la transcription
#[derive(serde::Serialize)]
pub struct Transcription {
    id: i64,            // ID unique auto-incrémenté SQLite
    filename: String,   // Nom du fichier audio transcrit
    audio_path: Option<String>, // Chemin du fichier audio
    text: String,       // Texte complet de la transcription
    model: String,      // Modèle utilisé
    segments: Option<String>, // Segments des transcriptions (timestamps + texte)
    created_at: String, // Date/heure de création
    /// Recherche uniquement : extrait du texte autour des mots trouvés (marqués)
    #[serde(skip_serializing_if = "Option::is_none")]
    snippet: Option<String>,
    /// Recherche uniquement : nom du fichier avec les mots trouvés marqués
    #[serde(skip_serializing_if = "Option::is_none")]
    filename_match: Option<String>,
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
pub fn init_database(app: &tauri::AppHandle) -> Result<Connection, AppError> {
    // Chemin de la base SQLite
    let db_path = app
        .path()
        .app_local_data_dir()?
        .join("transcriptions.db");

    // Ouverture de la connexion SQLite
    let mut conn = Connection::open(&db_path)?;

    migrate(&mut conn)?;

    Ok(conn)
}

// --- Migrations du schéma ----------------------------------------------------------
//
// SQLite réserve dans l'en-tête de chaque base un entier libre, `PRAGMA user_version`
// (0 pour une base neuve). On y range le nombre de migrations déjà appliquées.
// Au démarrage, `migrate` applique celles qui manquent, dans l'ordre, chacune dans sa
// transaction : si l'une échoue, la base reste dans l'état de la précédente.
//
// Règle d'or : une migration publiée ne se modifie plus (des bases l'ont déjà appliquée).
// Pour changer le schéma, on AJOUTE une migration à la fin de la liste.

/// Un pointeur de fonction par migration : `MIGRATIONS[0]` amène la base en version 1, etc.
type Migration = fn(&Connection) -> rusqlite::Result<()>;

const MIGRATIONS: &[Migration] = &[
    migrate_base_schema,
    migrate_full_text_search,
];

/// Applique les migrations manquantes
fn migrate(conn: &mut Connection) -> Result<(), AppError> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;

    // `skip` : les `version` premières sont déjà appliquées. Une base plus récente
    // que l'application (retour à une ancienne version) n'est pas touchée
    for (index, step) in MIGRATIONS.iter().enumerate().skip(version as usize) {
        // `transaction()` exige `&mut Connection` : personne d'autre ne peut utiliser la
        // connexion pendant ce temps. Sans `commit()`, le `Drop` de la transaction l'annule
        let tx = conn.transaction()?;

        // `&tx` : une `Transaction` se déréférence en `Connection` (trait Deref)
        step(&tx)?;
        tx.pragma_update(None, "user_version", (index + 1) as i64)?;

        tx.commit()?;
    }

    Ok(())
}

/// Version 1 : la table des transcriptions
///
/// Les premières versions de Papotext créaient la table sans `segments` ni `audio_path`,
/// puis tentaient un `ALTER TABLE` à chaque démarrage en ignorant l'erreur. On ajoute
/// maintenant ces colonnes seulement si elles manquent
fn migrate_base_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch("
        CREATE TABLE IF NOT EXISTS transcriptions (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            filename    TEXT NOT NULL,
            text        TEXT NOT NULL,
            model       TEXT NOT NULL,
            created_at  TEXT NOT NULL,
            segments    TEXT,
            audio_path  TEXT
        );
    ")?;

    for column in ["segments", "audio_path"] {
        if !has_column(conn, "transcriptions", column)? {
            conn.execute_batch(&format!("ALTER TABLE transcriptions ADD COLUMN {column} TEXT;"))?;
        }
    }

    Ok(())
}

/// Indique si une table possède une colonne (`PRAGMA table_info` : une ligne par colonne)
fn has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;

    // La colonne 1 du résultat est le nom
    let names = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    Ok(names.iter().any(|name| name == column))
}

/// Version 2 : l'index de recherche plein texte (FTS5)
///
/// * Une TABLE VIRTUELLE : elle s'utilise comme une table, mais c'est le module FTS5
///   qui stocke et interroge les données, sous forme d'index inversé (pour chaque mot,
///   la liste des lignes qui le contiennent).
/// * `content='transcriptions'` : table à « contenu externe ». L'index ne recopie pas
///   les textes, il les relit dans `transcriptions` (même `rowid` que son `id`).
/// * `remove_diacritics 2` : « eleve » trouve « élève », sans distinction de casse.
/// * Les TRIGGERS tiennent l'index à jour : SQLite les exécute automatiquement après
///   chaque INSERT / UPDATE / DELETE sur `transcriptions`. Avec un contenu externe,
///   on retire une ligne de l'index en lui redonnant ses anciennes valeurs (commande
///   spéciale 'delete'), d'où `old.filename` et `old.text`.
/// * 'rebuild' indexe une fois les transcriptions déjà présentes.
fn migrate_full_text_search(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch("
        CREATE VIRTUAL TABLE transcriptions_fts USING fts5(
            filename,
            text,
            content = 'transcriptions',
            content_rowid = 'id',
            tokenize = 'unicode61 remove_diacritics 2'
        );

        CREATE TRIGGER transcriptions_fts_insert AFTER INSERT ON transcriptions BEGIN
            INSERT INTO transcriptions_fts (rowid, filename, text)
            VALUES (new.id, new.filename, new.text);
        END;

        CREATE TRIGGER transcriptions_fts_delete AFTER DELETE ON transcriptions BEGIN
            INSERT INTO transcriptions_fts (transcriptions_fts, rowid, filename, text)
            VALUES ('delete', old.id, old.filename, old.text);
        END;

        -- `OF filename, text` : recalculer les segments seuls ne touche pas l'index
        CREATE TRIGGER transcriptions_fts_update AFTER UPDATE OF filename, text ON transcriptions BEGIN
            INSERT INTO transcriptions_fts (transcriptions_fts, rowid, filename, text)
            VALUES ('delete', old.id, old.filename, old.text);
            INSERT INTO transcriptions_fts (rowid, filename, text)
            VALUES (new.id, new.filename, new.text);
        END;

        INSERT INTO transcriptions_fts (transcriptions_fts) VALUES ('rebuild');
    ")
}

/// Transforme la saisie de l'utilisateur en requête FTS5
///
/// FTS5 a sa propre syntaxe (`AND`, `OR`, `NOT`, guillemets, `*`, `-`, `:`…) : passée
/// telle quelle, une saisie comme `l'équipe -` ou `"prix` provoquerait une erreur de
/// syntaxe. Chaque mot est donc mis entre guillemets (il devient un simple texte à
/// chercher), suivi de `*` pour la recherche par préfixe : « réun » trouve « réunion ».
/// Les mots sont séparés par des espaces : FTS5 exige alors qu'ils soient TOUS présents.
///
/// `None` s'il ne reste aucun mot cherchable (saisie faite uniquement de ponctuation)
fn fts_query(input: &str) -> Option<String> {
    let terms: Vec<String> = input
        .split_whitespace()
        // Un guillemet fermerait la chaîne : on le retire du mot
        .map(|word| word.replace('"', ""))
        // Ponctuation seule : le tokenizer n'en garderait rien
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .map(|word| format!("\"{word}\"*"))
        .collect();

    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" "))
    }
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
) -> Result<(), AppError> {
    // Verrouillage de la connexion
    let db = state.db.lock()?;

    // Génération du timestamp
    let now = chrono::Local::now()
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();

    // Insertion SQL
    db.execute(
        "INSERT INTO transcriptions (filename, audio_path, text, model, created_at, segments) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![filename, audio_path, text, model, now, segments],
    )?;

    Ok(())
}

/// Récupération de l'historique
/// 
/// Sans recherche, la liste est triée par date ; avec une recherche, par pertinence.
///
/// # Arguments
/// * `state` - État global de l'application
/// * `page`  - Numéro de page demandé (base 1)
/// * `query` - Texte recherché (`None` = toute la liste)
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
) -> Result<TranscriptionPage, AppError> {
    let db = state.db.lock()?;

    // Une saisie faite seulement d'espaces n'est pas une recherche
    let query = query.as_deref().map(str::trim).filter(|q| !q.is_empty());

    query_page(&db, page, query)
}

/// Corps de `get_transcriptions`, séparé de la commande pour être testé sur une base en mémoire
fn query_page(db: &Connection, page: i64, query: Option<&str>) -> Result<TranscriptionPage, AppError> {
    // Une page minimum
    let page = page.max(1);
    let offset = (page - 1) * PAGE_SIZE;

    let (total, items) = match query {
        None => browse(db, offset)?,
        Some(input) => match fts_query(input) {
            Some(fts) => search(db, &fts, offset)?,
            // Que de la ponctuation : rien ne peut correspondre
            None => (0, Vec::new()),
        },
    };

    Ok(TranscriptionPage {
        items,
        total,
        page,
        page_size: PAGE_SIZE,
    })
}

/// Colonnes communes aux deux requêtes, dans l'ordre lu par `read_transcription`
const COLUMNS: &str = "t.id, t.filename, t.audio_path, t.text, t.model, t.created_at, t.segments";

/// Lit les 7 colonnes de `COLUMNS` ; `snippet` et `filename_match` restent vides
fn read_transcription(row: &rusqlite::Row) -> rusqlite::Result<Transcription> {
    Ok(Transcription {
        id: row.get(0)?,
        filename: row.get(1)?,
        audio_path: row.get(2)?,
        text: row.get(3)?,
        model: row.get(4)?,
        created_at: row.get(5)?,
        segments: row.get(6)?,
        snippet: None,
        filename_match: None,
    })
}

/// Toute la liste, de la plus récente à la plus ancienne
fn browse(db: &Connection, offset: i64) -> Result<(i64, Vec<Transcription>), AppError> {
    let total = db.query_row("SELECT COUNT(*) FROM transcriptions", [], |row| row.get(0))?;

    let mut stmt = db.prepare(&format!(
        "SELECT {COLUMNS} FROM transcriptions t
         ORDER BY t.created_at DESC, t.id DESC LIMIT ?1 OFFSET ?2"
    ))?;

    let items = stmt
        .query_map(rusqlite::params![PAGE_SIZE, offset], read_transcription)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    Ok((total, items))
}

/// Recherche plein texte, des résultats les plus pertinents aux moins pertinents
///
/// * `MATCH` interroge l'index (sans lire toutes les lignes, contrairement à `LIKE '%…%'`).
/// * `bm25()` note la pertinence : un mot rare, ou présent plusieurs fois dans un texte
///   court, compte plus. Plus la note est BASSE, meilleur est le résultat. Les poids
///   (10 pour le nom du fichier, 1 pour le texte) favorisent un mot trouvé dans le nom.
/// * `snippet()` renvoie un extrait d'environ 16 mots du texte (colonne 1) autour des mots
///   trouvés, qu'il entoure des marqueurs ; `highlight()` marque tout le nom (colonne 0).
fn search(db: &Connection, fts: &str, offset: i64) -> Result<(i64, Vec<Transcription>), AppError> {
    let total = db.query_row(
        "SELECT COUNT(*) FROM transcriptions_fts WHERE transcriptions_fts MATCH ?1",
        [fts],
        |row| row.get(0),
    )?;

    // La table virtuelle ne contient que l'index : on la joint à `transcriptions`
    // (même identifiant) pour récupérer les autres colonnes
    let mut stmt = db.prepare(&format!(
        "SELECT {COLUMNS},
                snippet(transcriptions_fts, 1, ?4, ?5, '…', 16),
                highlight(transcriptions_fts, 0, ?4, ?5)
         FROM transcriptions_fts
         JOIN transcriptions t ON t.id = transcriptions_fts.rowid
         WHERE transcriptions_fts MATCH ?1
         ORDER BY bm25(transcriptions_fts, 10.0, 1.0), t.created_at DESC
         LIMIT ?2 OFFSET ?3"
    ))?;

    let items = stmt
        .query_map(
            rusqlite::params![fts, PAGE_SIZE, offset, MATCH_START, MATCH_END],
            |row| {
                let mut transcription = read_transcription(row)?;
                transcription.snippet = row.get(7)?;
                transcription.filename_match = row.get(8)?;
                Ok(transcription)
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    Ok((total, items))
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
) -> Result<Option<String>, AppError> {
    // Le verrou est gardé pour la lecture ET l'écriture : aucune autre commande
    // ne peut modifier la ligne entre les deux
    let db = state.db.lock()?;

    let old_segments: Option<String> = db.query_row(
        "SELECT segments FROM transcriptions WHERE id = ?1",
        rusqlite::params![id],
        |row| row.get(0),
    )?;

    // Pas de segments (transcription live) ou JSON illisible : on n'en invente pas
    let segments = old_segments
        .and_then(|json| serde_json::from_str::<Vec<Segment>>(&json).ok())
        .map(|segs| realign_segments(&segs, &text))
        .and_then(|segs| serde_json::to_string(&segs).ok());

    db.execute(
        "UPDATE transcriptions SET text = ?1, segments = ?2 WHERE id = ?3",
        rusqlite::params![text, segments, id],
    )?;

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
) -> Result<(), AppError> {
    let db = state.db.lock()?;

    db.execute(
        "DELETE FROM transcriptions WHERE id = ?1",
        rusqlite::params![id],
    )?;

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
) -> Result<String, AppError> {
    let audio_path: Option<String> = {
        let db = state.db.lock()?;

        db.query_row(
            "SELECT audio_path FROM transcriptions WHERE id = ?1",
            rusqlite::params![id],
            |row| row.get(0),
        ).map_err(|_| AppError::AudioNotFound)?
    }; // verrou relâché ici, avant les accès disque

    let path = audio_path
        .filter(|p| std::path::Path::new(p).is_file())
        .ok_or_else(|| AppError::AudioNotFound)?;

    // Autorise ce fichier, et uniquement lui, dans la portée du protocole asset
    app.asset_protocol_scope()
        .allow_file(&path)?;

    Ok(path)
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
pub fn get_history_stats(state: tauri::State<AppState>) -> Result<HistoryStats, AppError> {
    let db = state.db.lock()?;

    let total: i64 = db.query_row(
        "SELECT COUNT(*) FROM transcriptions", [], |row| row.get(0)
    )?;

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

    // --- Migrations et recherche ------------------------------------------------------

    /// Base en mémoire, à jour
    fn database() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        migrate(&mut db).unwrap();
        db
    }

    fn insert(db: &Connection, filename: &str, text: &str, created_at: &str) -> i64 {
        db.execute(
            "INSERT INTO transcriptions (filename, text, model, created_at) VALUES (?1, ?2, 'ggml-small.bin', ?3)",
            rusqlite::params![filename, text, created_at],
        ).unwrap();
        db.last_insert_rowid()
    }

    /// Noms des fichiers trouvés, dans l'ordre renvoyé
    fn found(db: &Connection, query: &str) -> Vec<String> {
        query_page(db, 1, Some(query)).unwrap().items.into_iter().map(|t| t.filename).collect()
    }

    fn user_version(db: &Connection) -> i64 {
        db.pragma_query_value(None, "user_version", |row| row.get(0)).unwrap()
    }

    #[test]
    fn fts_query_quotes_every_word() {
        assert_eq!(fts_query("réun budget").as_deref(), Some(r#""réun"* "budget"*"#));
        // Les opérateurs FTS5 deviennent du texte ordinaire, les guillemets disparaissent
        assert_eq!(fts_query(r#"NOT "prix"#).as_deref(), Some(r#""NOT"* "prix"*"#));
        assert_eq!(fts_query(" - ? ... "), None);
    }

    #[test]
    fn migrations_run_once_and_set_the_version() {
        let mut db = database();
        assert_eq!(user_version(&db), MIGRATIONS.len() as i64);

        // Deuxième démarrage : rien à refaire (sinon CREATE VIRTUAL TABLE échouerait)
        migrate(&mut db).unwrap();
        assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
    }

    #[test]
    fn legacy_database_gets_missing_columns_and_indexes_existing_rows() {
        // Base d'une toute première version : ni segments, ni audio_path, version 0
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("
            CREATE TABLE transcriptions (
                id INTEGER PRIMARY KEY AUTOINCREMENT, filename TEXT NOT NULL,
                text TEXT NOT NULL, model TEXT NOT NULL, created_at TEXT NOT NULL
            );
            INSERT INTO transcriptions (filename, text, model, created_at)
            VALUES ('ancien.mp3', 'Compte rendu du conseil', 'ggml-base.bin', '2025-01-01');
        ").unwrap();

        migrate(&mut db).unwrap();

        assert!(has_column(&db, "transcriptions", "segments").unwrap());
        assert!(has_column(&db, "transcriptions", "audio_path").unwrap());
        // 'rebuild' a indexé la ligne qui existait avant la migration
        assert_eq!(found(&db, "conseil"), vec!["ancien.mp3"]);
    }

    #[test]
    fn search_ignores_accents_and_case_and_matches_prefixes() {
        let db = database();
        insert(&db, "cours.mp3", "L'ÉLÈVE prépare son exposé", "2026-01-01");

        assert_eq!(found(&db, "eleve"), vec!["cours.mp3"]);
        assert_eq!(found(&db, "prep expo"), vec!["cours.mp3"]);
        // Tous les mots doivent être présents
        assert!(found(&db, "eleve absent").is_empty());
    }

    #[test]
    fn triggers_keep_the_index_in_sync() {
        let db = database();
        let id = insert(&db, "a.mp3", "budget annuel", "2026-01-01");

        db.execute("UPDATE transcriptions SET text = 'planning trimestriel' WHERE id = ?1", [id]).unwrap();
        assert!(found(&db, "budget").is_empty());
        assert_eq!(found(&db, "planning"), vec!["a.mp3"]);

        db.execute("DELETE FROM transcriptions WHERE id = ?1", [id]).unwrap();
        assert!(found(&db, "planning").is_empty());
    }

    #[test]
    fn results_are_ranked_and_marked() {
        let db = database();
        insert(&db, "divers.mp3", "on parle un peu du budget puis de tout autre chose encore", "2026-03-01");
        insert(&db, "budget.mp3", "réunion budget", "2026-01-01");

        let page = query_page(&db, 1, Some("budget")).unwrap();
        assert_eq!(page.total, 2);

        // Le mot dans le nom du fichier pèse plus lourd : le résultat le plus ancien passe devant
        let first = &page.items[0];
        assert_eq!(first.filename, "budget.mp3");
        assert_eq!(first.filename_match.as_deref(), Some("\u{E000}budget\u{E001}.mp3"));
        assert_eq!(first.snippet.as_deref(), Some("réunion \u{E000}budget\u{E001}"));
    }

    #[test]
    fn browsing_is_sorted_by_date_without_snippets() {
        let db = database();
        insert(&db, "vieux.mp3", "a", "2025-01-01");
        insert(&db, "recent.mp3", "b", "2026-01-01");

        let page = query_page(&db, 1, None).unwrap();
        let names: Vec<&str> = page.items.iter().map(|t| t.filename.as_str()).collect();

        assert_eq!(names, vec!["recent.mp3", "vieux.mp3"]);
        assert!(page.items[0].snippet.is_none());
    }

    #[test]
    fn punctuation_only_search_finds_nothing() {
        let db = database();
        insert(&db, "a.mp3", "texte", "2026-01-01");

        let page = query_page(&db, 1, Some("?!")).unwrap();
        assert_eq!(page.total, 0);
        assert!(page.items.is_empty());
    }
}

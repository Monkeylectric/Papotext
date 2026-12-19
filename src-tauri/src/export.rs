//! Export d'une transcription de l'historique : TXT, SRT, VTT, JSON et DOCX
//!
//! Deux étapes bien séparées :
//! 1. `render` produit le contenu du fichier, en mémoire. Ce sont des fonctions PURES
//!    (mêmes entrées → même résultat, aucun accès au disque ni à l'interface) : faciles à tester.
//! 2. `export_transcription` lit la transcription en base, appelle `render`, demande où
//!    enregistrer, puis écrit le fichier.

use std::io::Write;
use rusqlite::{Connection, OptionalExtension};
use crate::AppState;
use crate::audio::Segment;
use crate::errors::AppError;

/// Formats d'export (mêmes valeurs que côté front : "txt", "srt"…)
///
/// `Copy` : l'enum ne contient aucune donnée, le copier ne coûte rien
#[derive(serde::Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    Txt,  // Texte brut
    Srt,  // Sous-titres (lecteurs vidéo, montage)
    Vtt,  // Sous-titres web (balise <track> du HTML, YouTube…)
    Json, // Données horodatées, pour l'archivage ou un autre logiciel
    Docx, // Document Word / LibreOffice
}

impl ExportFormat {
    fn extension(self) -> &'static str {
        match self {
            Self::Txt  => "txt",
            Self::Srt  => "srt",
            Self::Vtt  => "vtt",
            Self::Json => "json",
            Self::Docx => "docx",
        }
    }

    /// Nom affiché dans le filtre de la boîte « Enregistrer sous »
    fn filter_name(self) -> &'static str {
        match self {
            Self::Txt  => "TXT",
            Self::Srt  => "SRT",
            Self::Vtt  => "WebVTT",
            Self::Json => "JSON",
            Self::Docx => "Word (DOCX)",
        }
    }

    /// Les sous-titres n'ont aucun sens sans horodatage
    fn needs_segments(self) -> bool {
        matches!(self, Self::Srt | Self::Vtt)
    }
}

/// Ce dont les formats ont besoin, lu en base
struct ExportSource {
    filename: String,
    text: String,
    model: String,
    created_at: String,
    segments: Vec<Segment>, // Vide pour une session live (pas d'horodatage)
}

impl ExportSource {
    /// Lit une transcription en base
    ///
    /// `Ok(None)` si l'id n'existe pas (supprimée entre-temps)
    fn load(db: &Connection, id: i64) -> Result<Option<Self>, AppError> {
        let row = db.query_row(
            "SELECT filename, text, model, created_at, segments FROM transcriptions WHERE id = ?1",
            [id],
            |row| Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
            )),
        )
        // `optional()` (trait `OptionalExtension`) : « aucune ligne » devient `Ok(None)`
        // au lieu d'une erreur
        .optional()?;

        let Some((filename, text, model, created_at, segments)) = row else {
            return Ok(None);
        };

        // Des segments illisibles ne doivent pas empêcher l'export du texte
        let segments = segments
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();

        Ok(Some(ExportSource { filename, text, model, created_at, segments }))
    }

    /// Segments à exporter en sous-titres : sans texte, un sous-titre serait vide
    fn cues(&self) -> impl Iterator<Item = &Segment> {
        self.segments.iter().filter(|seg| !seg.text.trim().is_empty())
    }
}

/// Produit le contenu du fichier
fn render(format: ExportFormat, source: &ExportSource) -> Result<Vec<u8>, AppError> {
    // `match` exhaustif : un nouveau format oublié ici ne compilerait pas
    Ok(match format {
        ExportFormat::Txt  => source.text.clone().into_bytes(),
        ExportFormat::Srt  => render_srt(source).into_bytes(),
        ExportFormat::Vtt  => render_vtt(source).into_bytes(),
        ExportFormat::Json => render_json(source)?,
        ExportFormat::Docx => render_docx(source)?,
    })
}

// --- Horodatage --------------------------------------------------------------------

/// Centisecondes → `HH:MM:SS<séparateur>mmm`
///
/// Le SRT sépare les millisecondes par une virgule, le WebVTT par un point
fn timestamp(cs: i64, separator: char) -> String {
    let total_ms = cs.max(0) * 10;

    format!(
        "{:02}:{:02}:{:02}{separator}{:03}",
        total_ms / 3_600_000,
        (total_ms / 60_000) % 60,
        (total_ms / 1000) % 60,
        total_ms % 1000,
    )
}

/// Centisecondes → `HH:MM:SS` (repères dans le DOCX)
fn clock(cs: i64) -> String {
    let total_s = cs.max(0) / 100;

    format!("{:02}:{:02}:{:02}", total_s / 3600, (total_s / 60) % 60, total_s % 60)
}

// --- SRT et WebVTT ---------------------------------------------------------------------

/// ```text
/// 1
/// 00:00:01,230 --> 00:00:04,560
/// Bonjour à tous.
///
/// ```
fn render_srt(source: &ExportSource) -> String {
    let mut srt = String::new();

    // `enumerate` APRÈS le filtre : la numérotation reste continue (1, 2, 3…)
    for (i, seg) in source.cues().enumerate() {
        srt.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            i + 1,
            timestamp(seg.t0, ','),
            timestamp(seg.t1, ','),
            seg.text.trim(),
        ));
    }

    srt
}

/// ```text
/// WEBVTT
///
/// 00:00:01.230 --> 00:00:04.560
/// Bonjour à tous.
///
/// ```
fn render_vtt(source: &ExportSource) -> String {
    let mut vtt = String::from("WEBVTT\n\n");

    for seg in source.cues() {
        vtt.push_str(&format!(
            "{} --> {}\n{}\n\n",
            timestamp(seg.t0, '.'),
            timestamp(seg.t1, '.'),
            escape_vtt(seg.text.trim()),
        ));
    }

    vtt
}

/// Dans un sous-titre WebVTT, `<` ouvre une balise (<b>, <i>…) et `&` une entité :
/// il faut les échapper. `-->` est interdit (il annonce une nouvelle plage horaire)
fn escape_vtt(text: &str) -> String {
    text.replace('&', "&amp;") // en premier, sinon on ré-échapperait les « & » ajoutés ensuite
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

// --- JSON ----------------------------------------------------------------------------

/// Forme du fichier JSON. Des structs dédiées plutôt que `Segment` directement : le
/// format exporté est un contrat avec d'autres logiciels, il ne doit pas changer si la
/// structure interne de Papotext évolue
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonExport<'a> {
    file: &'a str,
    model: &'a str,
    created_at: &'a str,
    text: &'a str,
    segments: Vec<JsonSegment<'a>>,
}

#[derive(serde::Serialize)]
struct JsonSegment<'a> {
    start: f64, // secondes, plus universel que les centisecondes de Whisper
    end: f64,
    text: &'a str,
}

fn render_json(source: &ExportSource) -> Result<Vec<u8>, AppError> {
    // Les `&'a str` EMPRUNTENT les chaînes de `source` : aucune copie du texte
    let export = JsonExport {
        file: &source.filename,
        model: &source.model,
        created_at: &source.created_at,
        text: &source.text,
        segments: source.segments
            .iter()
            .map(|seg| JsonSegment {
                start: seg.t0 as f64 / 100.0,
                end: seg.t1 as f64 / 100.0,
                text: seg.text.trim(),
            })
            .collect(),
    };

    Ok(serde_json::to_vec_pretty(&export)?)
}

// --- DOCX ------------------------------------------------------------------------------
//
// Un .docx est une archive zip qui contient des fichiers XML. Trois suffisent :
// * [Content_Types].xml : le type de chaque fichier de l'archive ;
// * _rels/.rels         : « le document principal est word/document.xml » ;
// * word/document.xml   : le contenu, en paragraphes (<w:p>) faits de morceaux de
//   texte (<w:r>, « run ») qui portent leur mise en forme (<w:rPr>).

const CONTENT_TYPES_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#;

const RELS_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

/// Échappe un texte pour l'insérer dans du XML
///
/// Supprime aussi les caractères de contrôle, interdits en XML 1.0 : un seul suffirait
/// à ce que Word refuse d'ouvrir le fichier (« contenu illisible »)
fn escape_xml(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());

    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\t' => escaped.push(' '),
            c if c.is_control() => {}
            c => escaped.push(c),
        }
    }

    escaped
}

/// Un morceau de texte et sa mise en forme
struct Run<'a> {
    text: &'a str,
    bold: bool,
    grey: bool,
    /// Taille en DEMI-points (unité de Word) : 32 = 16 pt ; `None` = taille par défaut
    size: Option<u32>,
}

impl<'a> Run<'a> {
    fn plain(text: &'a str) -> Self {
        Run { text, bold: false, grey: false, size: None }
    }

    fn to_xml(&self) -> String {
        let mut props = String::new();
        if self.bold { props.push_str("<w:b/>"); }
        if self.grey { props.push_str(r#"<w:color w:val="7F7F7F"/>"#); }
        if let Some(size) = self.size { props.push_str(&format!(r#"<w:sz w:val="{size}"/>"#)); }

        let props = if props.is_empty() { props } else { format!("<w:rPr>{props}</w:rPr>") };

        // `xml:space="preserve"` : sinon Word supprime les espaces en début et fin de morceau
        format!(r#"<w:r>{props}<w:t xml:space="preserve">{}</w:t></w:r>"#, escape_xml(self.text))
    }
}

/// Un paragraphe fait de plusieurs morceaux
fn paragraph(runs: &[Run]) -> String {
    let content: String = runs.iter().map(Run::to_xml).collect();
    format!("<w:p>{content}</w:p>")
}

/// Contenu de word/document.xml
fn document_xml(source: &ExportSource) -> String {
    let mut body = String::new();

    // Titre, puis une ligne d'informations en gris
    body.push_str(&paragraph(&[Run { text: &source.filename, bold: true, grey: false, size: Some(32) }]));
    let info = format!("{} · {}", source.created_at, source.model);
    body.push_str(&paragraph(&[Run { text: &info, bold: false, grey: true, size: Some(18) }]));
    body.push_str(&paragraph(&[]));

    if source.segments.is_empty() {
        // Pas d'horodatage (session live) : un paragraphe par ligne du texte
        for line in source.text.lines() {
            body.push_str(&paragraph(&[Run::plain(line)]));
        }
    } else {
        // Un paragraphe par segment, précédé de son repère horaire en gris
        for seg in source.cues() {
            let time = format!("[{}]  ", clock(seg.t0));

            body.push_str(&paragraph(&[
                Run { text: &time, bold: false, grey: true, size: None },
                Run::plain(seg.text.trim()),
            ]));
        }
    }

    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}</w:body></w:document>"#
    )
}

fn render_docx(source: &ExportSource) -> Result<Vec<u8>, AppError> {
    use zip::write::{SimpleFileOptions, ZipWriter};

    // L'archive est écrite en mémoire : `Cursor<Vec<u8>>` se comporte comme un fichier
    // (lecture, écriture, déplacement), mais dans un simple vecteur d'octets
    let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    let files = [
        ("[Content_Types].xml", CONTENT_TYPES_XML.to_string()),
        ("_rels/.rels", RELS_XML.to_string()),
        ("word/document.xml", document_xml(source)),
    ];

    for (name, content) in files {
        zip.start_file(name, options).map_err(docx_error)?;
        zip.write_all(content.as_bytes())?;
    }

    // `finish` écrit l'index de fin d'archive et rend le Cursor : on en sort le Vec
    Ok(zip.finish().map_err(docx_error)?.into_inner())
}

/// Les erreurs de la crate zip deviennent une erreur interne
fn docx_error(error: zip::result::ZipError) -> AppError {
    AppError::Export(error.to_string())
}

// --- Commande ------------------------------------------------------------------------

/// Exporte une transcription de l'historique dans le format choisi
///
/// Le front n'envoie que l'id : le contenu est relu en base, il correspond donc
/// toujours à ce qui est enregistré (texte corrigé, segments recalés)
///
/// # Errors
/// * `error.history.not_found` si la transcription n'existe plus
/// * `error.history.no_segments` pour des sous-titres sans horodatage
/// * Si l'écriture du fichier échoue
#[tauri::command]
pub async fn export_transcription(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    id: i64,
    format: ExportFormat,
) -> Result<(), AppError> {
    use tauri_plugin_dialog::DialogExt;

    // Le verrou est relâché à la fin de l'instruction : la base n'est pas bloquée
    // pendant que la fenêtre « Enregistrer sous » est ouverte.
    // `&*` : `*` traverse le `MutexGuard` (trait Deref) jusqu'à la `Connection`, `&` l'emprunte.
    // Sans lui, le compilateur cherche à convertir le guard lui-même via le `?`, et échoue
    let source = ExportSource::load(&*state.db.lock()?, id)?
        .ok_or(AppError::TranscriptionNotFound)?;

    if format.needs_segments() && source.cues().next().is_none() {
        return Err(AppError::NoSegments);
    }

    let content = render(format, &source)?;

    // Nom suggéré : nom du fichier audio, avec l'extension du format
    let suggested = std::path::Path::new(&source.filename)
        .with_extension(format.extension())
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| format!("transcription.{}", format.extension()));

    let path = app.dialog()
        .file()
        .set_file_name(&suggested)
        .add_filter(format.filter_name(), &[format.extension()])
        .blocking_save_file();

    // `None` : l'utilisateur a fermé la fenêtre, ce n'est pas une erreur
    if let Some(path) = path {
        let path = path.into_path().map_err(|_| AppError::InvalidPath)?;
        std::fs::write(&path, content)?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn seg(t0: i64, t1: i64, text: &str) -> Segment {
        Segment { t0, t1, text: text.into() }
    }

    fn source(segments: Vec<Segment>) -> ExportSource {
        ExportSource {
            filename: "Réunion.mp3".into(),
            text: "Bonjour à tous. Ça commence.".into(),
            model: "ggml-small.bin".into(),
            created_at: "2026-12-19 10:00:00".into(),
            segments,
        }
    }

    fn sample() -> ExportSource {
        source(vec![
            seg(123, 456, " Bonjour à tous."),
            seg(456, 500, "  "), // segment vide : ignoré dans les sous-titres
            seg(366_100, 370_000, "Ça <commence> & c'est parti."),
        ])
    }

    #[test]
    fn timestamps_use_the_right_separator() {
        assert_eq!(timestamp(123, ','), "00:00:01,230");
        assert_eq!(timestamp(366_100, '.'), "01:01:01.000");
        assert_eq!(timestamp(-5, '.'), "00:00:00.000");
        assert_eq!(clock(366_199), "01:01:01");
    }

    #[test]
    fn srt_skips_empty_cues_and_keeps_numbering_continuous() {
        assert_eq!(
            render_srt(&sample()),
            "1\n00:00:01,230 --> 00:00:04,560\nBonjour à tous.\n\n\
             2\n01:01:01,000 --> 01:01:40,000\nÇa <commence> & c'est parti.\n\n",
        );
    }

    #[test]
    fn vtt_has_a_header_and_escapes_markup() {
        assert_eq!(
            render_vtt(&sample()),
            "WEBVTT\n\n\
             00:00:01.230 --> 00:00:04.560\nBonjour à tous.\n\n\
             01:01:01.000 --> 01:01:40.000\nÇa &lt;commence&gt; &amp; c'est parti.\n\n",
        );
    }

    #[test]
    fn json_uses_seconds_and_camel_case() {
        let json: serde_json::Value = serde_json::from_slice(&render_json(&sample()).unwrap()).unwrap();

        assert_eq!(json["file"], "Réunion.mp3");
        assert_eq!(json["createdAt"], "2026-12-19 10:00:00");
        assert_eq!(json["segments"][0]["start"], 1.23);
        assert_eq!(json["segments"][0]["end"], 4.56);
        assert_eq!(json["segments"][0]["text"], "Bonjour à tous.");
    }

    #[test]
    fn xml_escaping_removes_control_characters() {
        assert_eq!(escape_xml("a < b & \"c\"\u{0}\u{7}\td"), "a &lt; b &amp; &quot;c&quot; d");
    }

    #[test]
    fn docx_is_a_zip_with_the_three_required_parts() {
        let bytes = render_docx(&sample()).unwrap();
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();

        for name in ["[Content_Types].xml", "_rels/.rels", "word/document.xml"] {
            assert!(archive.by_name(name).is_ok(), "{name} manquant");
        }

        let mut document = String::new();
        archive.by_name("word/document.xml").unwrap().read_to_string(&mut document).unwrap();

        assert!(document.contains("[00:00:01]"));
        assert!(document.contains("Ça &lt;commence&gt; &amp; c'est parti."));
    }

    #[test]
    fn docx_without_segments_uses_the_text_lines() {
        let mut live = source(Vec::new());
        live.text = "Première ligne\nDeuxième ligne".into();

        let document = document_xml(&live);

        assert!(document.contains(">Première ligne<"));
        assert!(document.contains(">Deuxième ligne<"));
    }

    #[test]
    fn only_subtitles_need_segments() {
        assert!(ExportFormat::Srt.needs_segments());
        assert!(ExportFormat::Vtt.needs_segments());
        assert!(!ExportFormat::Docx.needs_segments());
        assert!(!ExportFormat::Json.needs_segments());
    }

    #[test]
    fn format_is_read_from_lowercase_json() {
        let format: ExportFormat = serde_json::from_value("vtt".into()).unwrap();
        assert_eq!(format, ExportFormat::Vtt);
    }

    #[test]
    fn load_reads_a_row_and_reports_a_missing_one() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE transcriptions (id INTEGER PRIMARY KEY, filename TEXT, text TEXT,
             model TEXT, created_at TEXT, segments TEXT);
             INSERT INTO transcriptions VALUES
               (1, 'a.mp3', 'Salut', 'ggml-small.bin', '2026-12-19', '[{\"t0\":0,\"t1\":100,\"text\":\"Salut\"}]'),
               (2, 'Live', 'Direct', 'ggml-small.bin', '2026-12-19', NULL);",
        ).unwrap();

        let first = ExportSource::load(&db, 1).unwrap().unwrap();
        assert_eq!(first.segments, vec![seg(0, 100, "Salut")]);

        let live = ExportSource::load(&db, 2).unwrap().unwrap();
        assert!(live.segments.is_empty());

        assert!(ExportSource::load(&db, 99).unwrap().is_none());
    }
}

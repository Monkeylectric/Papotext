use tauri::{Emitter, Manager};
use tauri_plugin_shell::ShellExt;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::task::JoinSet;
use whisper_rs::{
    FullParams,
    SamplingStrategy,
    WhisperContext,
    WhisperContextParameters
};
use crate::AppState;
use crate::WhisperEngine;
use crate::models::get_models_dir;
use crate::settings::get_selected_model;
use crate::history::save_transcription;
use crate::errors::{err, err_detail, err_segment};

#[derive(serde::Serialize, Clone)]
pub struct Segment {
    pub t0: i64,   // début en centisecondes
    pub t1: i64,   // fin en centisecondes
    pub text: String,
}

/// Gestion automatique des fichiers temporaires
struct TempFiles {
    // Liste des fichiers à supprimer automatiquement.
    paths: Vec<std::path::PathBuf>,
}

impl TempFiles {
    fn new(paths: Vec<std::path::PathBuf>) -> Self {
        Self { paths }
    }
}

/// RAII cleanup automatique
impl Drop for TempFiles {
    fn drop(&mut self) {
        // Supprime chaque fichier.
        for path in &self.paths {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Pipeline principal pour les fichiers complets
fn audio_filters_full() -> String {
    [
        "highpass=f=80",  // Coupe les fréquences très basses
        "lowpass=f=8000", // Coupe les très hautes fréquences
        "afftdn=nf=-25",  // Réduction de bruit fréquentielle
        "acompressor=threshold=-20dB:ratio=4:attack=5:release=50", // Homogénéise le volume de la voix
        "loudnorm",      // Normalisation du volume
        //"silenceremove=start_periods=1:start_threshold=-50dB:stop_periods=1:stop_threshold=-50dB", // suppression automatique des silences
    ].join(",")
}

/// Pipeline pour les segments audio
fn audio_filters_segments() -> String {
    [
        "highpass=f=80",
        "lowpass=f=8000",
        "afftdn=nf=-25",
        "acompressor=threshold=-20dB:ratio=4:attack=5:release=50",
        "loudnorm",
    ].join(",")
}

/// Pipeline léger pour le temps réel
fn audio_filters_realtime() -> String {
    [
        "highpass=f=80",
        "lowpass=f=8000",
        "acompressor=threshold=-20dB:ratio=4:attack=5:release=50",
        "loudnorm",
    ].join(",")
}

/// En dessous d'1 s d'audio (16 000 échantillons à 16 kHz), Whisper plante ou ne renvoie rien
const MIN_SAMPLES: usize = 16_000;

/// Résultat brut d'une inférence Whisper
#[derive(Default)]
struct WhisperOutput {
    text: String,          // Texte complet
    segments: Vec<Segment>, // Segments horodatés
    last_tokens: Vec<i32>, // Tokens du dernier segment (contexte du mode live)
}

/// Lecture d'un WAV 16 kHz mono et conversion en f32
///
/// Whisper attend des échantillons entre -1.0 et 1.0, le WAV contient des i16
fn read_wav_samples(path: &Path) -> Result<Vec<f32>, String> {
    let mut reader = hound::WavReader::open(path)
        .map_err(|e| e.to_string())?;

    reader
        .samples::<i16>()
        .map(|s| s.map(|v| v as f32 / 32768.0))
        .collect::<Result<Vec<f32>, _>>()
        .map_err(|e| e.to_string())
}

/// Callback appelé par whisper.cpp pendant le calcul : `true` = arrêter
///
/// # Safety
/// `user_data` doit pointer vers un `AtomicBool` valide pendant tout l'appel à `full()`
unsafe extern "C" fn abort_trampoline(user_data: *mut c_void) -> bool {
    let flag = unsafe { &*(user_data as *const AtomicBool) };
    flag.load(Ordering::Relaxed)
}

/// Exécute une inférence Whisper (travail CPU bloquant : à appeler dans `spawn_blocking`)
///
/// # Arguments
/// * `ctx`       - Contexte Whisper (modèle chargé)
/// * `params`    - Paramètres déjà configurés par l'appelant
/// * `samples`   - Audio 16 kHz mono en f32
/// * `cancel`    - Flag d'annulation surveillé pendant le calcul (None = non annulable)
/// * `offset_cs` - Décalage ajouté aux timestamps, en centisecondes
///
/// # Errors
/// * `error.audio.cancelled` si le flag d'annulation est levé
/// * Si la création de l'état ou la transcription échoue
fn run_whisper(
    ctx: &WhisperContext,
    mut params: FullParams,
    samples: &[f32],
    cancel: Option<&AtomicBool>,
    offset_cs: i64,
) -> Result<WhisperOutput, String> {
    if samples.len() < MIN_SAMPLES {
        return Ok(WhisperOutput::default());
    }

    if let Some(flag) = cancel {
        // Annulé avant même de commencer : inutile de lancer le calcul
        if flag.load(Ordering::SeqCst) {
            return Err(err("error.audio.cancelled"));
        }

        // SAFETY : `flag` est emprunté pour toute la durée de cette fonction,
        // donc il reste valide pendant tout l'appel à `full()` ci-dessous
        unsafe {
            params.set_abort_callback(Some(abort_trampoline));
            params.set_abort_callback_user_data(flag as *const AtomicBool as *mut c_void);
        }
    }

    let mut whisper_state = ctx.create_state()
        .map_err(|e| e.to_string())?;

    let result = whisper_state.full(params, samples);

    // Si on a été interrompu, `full()` renvoie une erreur générique : on la remplace
    if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
        return Err(err("error.audio.cancelled"));
    }
    result.map_err(|e| e.to_string())?;

    let n = whisper_state.full_n_segments();
    let mut output = WhisperOutput::default();

    for i in 0..n {
        let Some(seg) = whisper_state.get_segment(i) else { continue };

        if let Ok(t) = seg.to_str() {
            output.segments.push(Segment {
                t0: seg.start_timestamp() + offset_cs,
                t1: seg.end_timestamp() + offset_cs,
                text: t.trim().to_string(),
            });
            output.text.push_str(t);
        }

        // Tokens du dernier segment uniquement
        if i == n - 1 {
            output.last_tokens = (0..seg.n_tokens())
                .filter_map(|t| seg.get_token(t))
                .map(|token| token.token_id())
                .collect();
        }
    }

    output.text = output.text.trim().to_string();

    Ok(output)
}

/// Conversion audio vers WAV mono 16kHz
/// 
/// # Arguments
/// * `input` - Chemin vers le fichier source
/// * `app`   - Handle Tauri pour accéder au sidecar ffmpeg
/// 
/// # Returns
/// Le chemin vers le fichier WAV temporaire généré
/// 
/// # Errors
/// Retourne une erreur si ffmpeg échoue ou si le chemin est invalide
pub async fn convert_to_wav_16k(
    input: &str, 
    app: &tauri::AppHandle
) -> Result<PathBuf, String> {
    // Dossier temporaire système (cross-platform)
    let temp_dir = std::env::temp_dir();

    // Création d'un nom unique basé sur le timestamp pour éviter les conflits
    let filename = format!(
        "transcription_{}.wav",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_millis()
    );

    // Chemin final du fichier converti
    let output = temp_dir.join(&filename);

    let output_str = output.to_str()
        // .ok_or("chemin temporaire invalide")?
        .ok_or_else(|| err("error.audio.temp_path"))?
        .to_string();

    // Pipeline de filtres audio
    let audio_filters = audio_filters_full();

    // Lance ffmpeg embarqué
    let ffmpeg = app.shell()
        .sidecar("ffmpeg")
        .map_err(|e| e.to_string())?
        .args([
            "-i", input,    // Fichier source
            "-ar", "16000", // Fréquence d'échantillonnage 16000 Hz (requis par Whisper)
            "-ac", "1",     // Mono (1 canal)
            "-af", &audio_filters, // Filtres audio
            "-y",           // Écrase si le fichier existe déjà
            &output_str,    // Fichier de sortie
        ]);

    let ffmpeg_result = ffmpeg.output()
        .await
        .map_err(|e| e.to_string())?;

    // Vérifier que ffmpeg a réussi
    if !ffmpeg_result.status.success() {
        let stderr = String::from_utf8_lossy(&ffmpeg_result.stderr);
        let detail = stderr.lines()
            .filter(|l| l.contains("Error") || l.contains("Invalid") || l.contains("No such file"))
            .last()
            .unwrap_or("erreur inconnue");

        // return Err(format!("Impossible de lire le fichier audio : {}", detail));
        return Err(err_detail("error.audio.ffmpeg", detail));
    }

    Ok(output)
}

/// Lecture de la durée totale du fichier audio
/// 
/// # Arguments
/// * `input` - Chemin vers le fichier source
/// * `app`   - Handle Tauri pour accéder au sidecar ffmpeg
/// 
/// # Returns
/// La durée du fichier audio
/// 
/// # Errors
/// Retourne une erreur si ffmpeg échoue ou si le chemin est invalide
async fn get_duration(
    input: &str, 
    app: &tauri::AppHandle
) -> Result<f64, String> {
    let result = app.shell()
        .sidecar("ffmpeg")
        .map_err(|e| e.to_string())?
        .args(["-i", input, "-f", "null", "-"])
        .output()
        .await
        .map_err(|e| e.to_string())?;

    let stderr = String::from_utf8_lossy(&result.stderr);

    // Format : "Duration: HH:MM:SS.ms"
    for line in stderr.lines() {
        if line.contains("Duration:") {
            if let Some(dur) = line.split("Duration:").nth(1)
                .and_then(|s| s.split(',').next())
                .map(|s| s.trim())
            {
                let parts: Vec<&str> = dur.split(':').collect();
                if parts.len() == 3 {
                    let h: f64 = parts[0].parse().unwrap_or(0.0);
                    let m: f64 = parts[1].parse().unwrap_or(0.0);
                    let s: f64 = parts[2].parse().unwrap_or(0.0);

                    return Ok(h * 3600.0 + m * 60.0 + s);
                }
            }
        }
    }

    // Err("impossible de lire la durée".to_string())
    Err(err("error.audio.duration"))
}

/// Détection des silences
/// 
/// # Arguments
/// * `input` - Chemin vers le fichier source
/// * `app`   - Handle Tauri pour accéder au sidecar ffmpeg
/// 
/// # Returns
/// Les timestamps des silences dans le fichier
/// 
/// # Errors
/// Retourne une erreur si ffmpeg échoue
async fn detect_splits(
    input: &str, 
    app: &tauri::AppHandle
) -> Result<Vec<f64>, String> {
    let result = app.shell()
        .sidecar("ffmpeg")
        .map_err(|e| e.to_string())?
        .args([
            "-i", input, 
            // Détection des silences
            "-af", "silencedetect=noise=-30dB:duration=0.5", 
            "-f", "null", 
            "-"
        ])
        .output()
        .await
        .map_err(|e| e.to_string())?;

    let stderr = String::from_utf8_lossy(&result.stderr);
    // Premier split toujours à 0
    let mut splits = vec![0.0f64];

    // Parse les timestamps de silence_end
    for line in stderr.lines() {
        if line.contains("silence_end") {
            if let Some(ts) = line.split("silence_end:").nth(1)
                .and_then(|s| s.split('|').next())
                .and_then(|s| s.trim().parse::<f64>().ok())
            {
                splits.push(ts);
            }
        }
    }

    Ok(splits)
}

/// Construction des segments audio
/// Créée des segments (~30s max) en essayant de couper sur les silences
/// 
/// # Arguments
/// * `splits`   - Tableau des timestamps des silences du fichier
/// * `total`    - Durée total du fichier
/// * `max_secs` - Maximum de secondes du segment à ne pas dépasser
/// 
/// # Returns
/// Les segments de type Vec<(début, fin)>
fn build_segments(
    splits: Vec<f64>, 
    total: f64, 
    max_secs: f64
) -> Vec<(f64, f64)> {
    let mut segments = Vec::new();
    let mut start = 0.0f64;

    for &split in &splits[1..] {
        // Si le segment dépasse max_secs on coupe ici
        if split - start >= max_secs {
            segments.push((start, split));
            start = split;
        }
    }

    // Ajoute le dernier segment
    if start < total {
        segments.push((start, total));
    }

    // Fallback : pas de silence détecté, un seul segment (tout le fichier)
    if segments.is_empty() {
        segments.push((0.0, total));
    }

    // Fusionne un dernier segment trop court avec le précédent
    const MIN_SEGMENT_SECS: f64 = 1.0;

    if segments.len() > 1 {
        let last = *segments.last().unwrap();

        if last.1 - last.0 < MIN_SEGMENT_SECS {
            segments.pop();

            if let Some(prev) = segments.last_mut() { prev.1 = last.1; }
        }
    }

    segments
}

/// Nombre de threads CPU que l'utilisateur autorise (curseur CPU des réglages)
fn usable_threads(app: &tauri::AppHandle) -> usize {
    let total_threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);

    let cpu_percent = crate::settings::get_cpu_usage(app.clone())
        .unwrap_or(75) as f64 / 100.0;

    ((total_threads as f64 * cpu_percent) as usize).max(1)
}

/// Calcule combien de segments transcrire en parallèle, et avec combien de threads chacun
///
/// Le modèle n'est chargé qu'une fois : chaque segment supplémentaire ne coûte que
/// son `WhisperState` (KV-cache, buffers de calcul). Comme ces buffers grossissent avec
/// la taille du modèle, on les estime à la moitié du modèle, avec un minimum de 300 Mo.
/// C'est une estimation volontairement prudente, à ajuster après mesure
///
/// Recalculé à chaque transcription : changer le curseur CPU ne recharge plus le modèle
///
/// # Arguments
/// * `app`         - Handle Tauri
/// * `model_bytes` - Taille du modèle chargé
///
/// # Returns
/// `(nombre de segments simultanés, threads par segment)`
fn plan_parallelism(app: &tauri::AppHandle, model_bytes: u64) -> (usize, i32) {
    use sysinfo::System;

    const MIN_STATE_BYTES: u64 = 300 * 1024 * 1024; // ~300 Mo
    let per_state_bytes = (model_bytes / 2).max(MIN_STATE_BYTES);

    // `System::new()` est vide : on ne rafraîchit que la mémoire
    // (`new_all()` énumère aussi tous les processus de la machine, c'est coûteux)
    let mut sys = System::new();
    sys.refresh_memory();

    // On ne réserve que la moitié de la RAM totale à Whisper, pour laisser de la marge
    // à l'OS, au webview Tauri et au reste de l'app. Le modèle est déjà dedans
    let ram_budget = sys.total_memory() / 2;
    let ram_parallelism = (ram_budget.saturating_sub(model_bytes) / per_state_bytes).max(1) as usize;

    let threads = usable_threads(app);
    let cpu_parallelism = threads.min(4);

    // On prend le plus restrictif des deux
    let parallelism = cpu_parallelism.min(ram_parallelism).max(1);
    let threads_per_segment = (threads / parallelism).max(1) as i32;

    (parallelism, threads_per_segment)
}

/// Charge (si besoin) le modèle sélectionné et le renvoie
///
/// Opération bloquante (lecture de plusieurs centaines de Mo sur le disque) :
/// à appeler dans `spawn_blocking`
///
/// Le verrou est gardé pendant le chargement : si le mode live et une transcription
/// de fichier arrivent en même temps, le second attend le premier au lieu de charger
/// le modèle une deuxième fois
///
/// # Arguments
/// * `app`   - Handle Tauri
/// * `state` - État global de l'application
///
/// # Errors
/// * Si le chemin du modèle est invalide
/// * Si le chargement du modèle échoue
fn load_engine(
    app: &tauri::AppHandle,
    state: &tauri::State<AppState>,
) -> Result<Arc<WhisperEngine>, String> {
    let selected_model = get_selected_model(app.clone())
        .unwrap_or_else(|_| "ggml-small.bin".to_string());

    let mut engine_lock = state.engine.lock()
        .map_err(|e| e.to_string())?;

    // Modèle déjà chargé : on renvoie juste une nouvelle référence (clone de l'Arc)
    if let Some(engine) = engine_lock.as_ref() {
        if engine.model_name == selected_model {
            return Ok(engine.clone());
        }
    }

    // Libère l'ancien modèle AVANT de charger le nouveau, sinon les deux seraient
    // en RAM en même temps. L'ancien `WhisperEngine` n'est réellement détruit que
    // lorsque le dernier `Arc` qui le référence disparaît
    *engine_lock = None;

    let model_path = get_models_dir(app)?.join(&selected_model);

    let model_bytes = std::fs::metadata(&model_path)
        .map_err(|e| e.to_string())?
        .len();

    let model_path_str = model_path.to_str()
        .ok_or_else(|| err("error.audio.path"))?;

    let ctx = WhisperContext::new_with_params(
        model_path_str,
        WhisperContextParameters::default(),
    ).map_err(|e| e.to_string())?;

    let engine = Arc::new(WhisperEngine {
        model_name: selected_model,
        model_bytes,
        ctx,
    });

    *engine_lock = Some(engine.clone());

    Ok(engine)
}

/// Version async de `load_engine`, exécutée dans le pool de threads bloquants
///
/// `AppHandle` est 'static (contrairement à `State<'_>`), on peut donc le déplacer
/// dans la closure et y récupérer l'état
async fn load_engine_async(app: &tauri::AppHandle) -> Result<Arc<WhisperEngine>, String> {
    let app = app.clone();

    tokio::task::spawn_blocking(move || load_engine(&app, &app.state::<AppState>()))
        .await
        .map_err(|e| e.to_string())?
}

/// Transcrit un segment audio en texte via Whisper
///
/// Extrait d'abord le segment du fichier source avec ffmpeg (conversion en WAV 16kHz mono),
/// puis exécute la transcription Whisper dans un thread bloquant dédié pour ne pas
/// bloquer le runtime Tokio
///
/// Le contexte Whisper est acquis uniquement dans `spawn_blocking` pour éviter
/// les contraintes `Send` liées au `MutexGuard`
///
/// # Arguments
/// * `input`               - Chemin vers le fichier audio source complet
/// * `start`               - Timestamp de début du segment en secondes
/// * `duration`            - Durée du segment en secondes
/// * `index`               - Index du segment (utilisé pour nommer le fichier temporaire)
/// * `app`                 - Handle Tauri pour accéder au sidecar ffmpeg
/// * `engine`              - Modèle Whisper partagé (un `WhisperState` propre est créé)
/// * `translate`           - Si `true`, traduit le résultat en anglais
/// * `threads_per_segment` - Nombre de threads CPU alloués à ce segment
///
/// # Returns
/// Le texte transcrit, nettoyé des espaces superflus
///
/// # Errors
/// * Si ffmpeg échoue à extraire ou convertir le segment
/// * Si la lecture du fichier WAV temporaire échoue
/// * Si la transcription Whisper échoue
/// * Si le thread `spawn_blocking` panique
async fn transcribe_segment_async(
    input: &str,
    start: f64,
    duration: f64,
    index: usize,
    app: &tauri::AppHandle,
    engine: Arc<WhisperEngine>,
    translate: bool,
    threads_per_segment: i32,
    cancel: Arc<AtomicBool>,
    language: &str,
) -> Result<(String, Vec<Segment>), String> {
    // Inutile d'extraire le segment avec ffmpeg si la transcription est annulée
    if cancel.load(Ordering::SeqCst) {
        return Err(err("error.audio.cancelled"));
    }

    let ts =std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let unique_id = ts ^ (&ts as *const _ as u128);

    // Création du fichier temporaire
    let temp_path = std::env::temp_dir()
        .join(format!("segment_{}_{}_{}.wav", index, start as u64, unique_id));

    // Nettoyage automatique
    let _guard = TempFiles::new(vec![temp_path.clone()]);
    // Pipeline audio
    let filters = audio_filters_segments();
    let temp_str = temp_path.to_str()
        //.ok_or("chemin invalide")?
        .ok_or_else(|| err("error.audio.path"))?
        .to_string();

    // Extraction du segment avec FFmpeg
    let ffmpeg_result = app.shell()
        .sidecar("ffmpeg")
        .map_err(|e| e.to_string())?
        .args([
            "-ss", &start.to_string(),    // Début du segment
            "-t",  &duration.to_string(), // Durée du segment
            "-i",  input,
            "-ar", "16000",               // Conversion Whisper
            "-ac", "1",
            "-af", &filters,
            "-y",
            &temp_str,
        ])
        .output()
        .await
        .map_err(|e| e.to_string())?;

    if !ffmpeg_result.status.success() {
        let stderr = String::from_utf8_lossy(&ffmpeg_result.stderr);
        let detail = stderr.lines()
            .filter(|l| l.contains("Error") || l.contains("Invalid"))
            .last()
            .unwrap_or("erreur inconnue");

        // return Err(format!("Erreur sur le segment {} : {}", index + 1, detail));
        return Err(err_segment("error.audio.segment", index + 1, detail));
    }

    let temp_path_clone = temp_path.clone();
    let language_owned = language.to_string();

    // Travail CPU-bound, évite de bloquer le runtime async Tokio
    // Pas de Mutex : le contexte est en lecture seule, chaque appel crée son propre état
    tokio::task::spawn_blocking(move || {
        let samples = read_wav_samples(&temp_path_clone)?;

        let beam_size = if duration > 1800.0 { 3 } else { 5 }; // < 30min = 5, sinon = 3

        let mut params = FullParams::new(SamplingStrategy::BeamSearch {
            beam_size,
            patience: 1.0,
        });
        params.set_language(Some(language_owned.as_str())); // Détection automatique langue
        params.set_print_progress(false);  // Désactive logs progression
        params.set_temperature(0.0);       // transcription déterministe
        params.set_translate(translate);   // Active traduction si coché
        params.set_n_threads(threads_per_segment); // Threads CPU utilisés

        // Les timestamps Whisper sont relatifs au segment : on les décale de son début
        let output = run_whisper(&engine.ctx, params, &samples, Some(&cancel), (start * 100.0) as i64)?;

        Ok::<(String, Vec<Segment>), String>((output.text, output.segments))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Transcrit un petit fichier audio en texte via Whisper
///
/// Extrait d'abord le fichier source avec ffmpeg (conversion en WAV 16kHz mono),
/// puis exécute la transcription Whisper dans un thread bloquant dédié pour ne pas
/// bloquer le runtime Tokio
/// 
/// Le contexte Whisper est acquis uniquement dans `spawn_blocking` pour éviter
/// les contraintes `Send` liées au `MutexGuard`
///
/// # Arguments
/// * `audio_path`     - Chemin vers le fichier audio source complet
/// * `app`            - Handle Tauri
/// * `state`          - État global de l'application
/// * `engine`         - Modèle Whisper chargé
/// * `n_threads`      - Threads CPU alloués (fichier seul : tous ceux autorisés)
/// * `translate`      - Si `true`, traduit le résultat en anglais
///
/// # Returns
/// Le texte transcrit
///
/// # Errors
/// * Si ffmpeg échoue à extraire ou convertir le segment
/// * Si la lecture du fichier WAV temporaire échoue
/// * Si la transcription Whisper échoue
/// * Si le thread `spawn_blocking` panique
async fn transcribe_short(
    audio_path: &str,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    engine: Arc<WhisperEngine>,
    n_threads: i32,
    translate: bool,
    language: String,
    cancel: Arc<AtomicBool>,
) -> Result<String, String> {
    // Conversion vers WAV 16kHz
    let converted_path = convert_to_wav_16k(audio_path, &app).await?;
    // Nettoyage automatique du fichier temporaire
    let _guard = TempFiles::new(vec![converted_path.clone()]);

    let converted_clone = converted_path.clone();
    let engine_clone = engine.clone();

    // Travail CPU-bound Whisper
    let text = tokio::task::spawn_blocking(move || {
        let samples = read_wav_samples(&converted_clone)?;

        let mut params = FullParams::new(SamplingStrategy::BeamSearch {
            beam_size: 5,
            patience: 1.0,
        });
        params.set_language(Some(language.as_str()));
        params.set_print_progress(false);
        params.set_temperature(0.0);
        params.set_translate(translate);
        params.set_n_threads(n_threads);

        let output = run_whisper(&engine_clone.ctx, params, &samples, Some(&cancel), 0)?;

        Ok::<(String, Vec<Segment>), String>((output.text, output.segments))
    })
    .await
    .map_err(|e| e.to_string())?;

    // déplie le Result<String, String> interne
    let (text, segments) = text?;

    // Extraction du nom de fichier
    let filename = std::path::Path::new(audio_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("inconnu")
        .to_string();

    // Sauvegarde dans l'historique
    let segments_json = serde_json::to_string(&segments).ok();
    let _ = save_transcription(state, filename, audio_path.to_string(), text.trim().to_string(), engine.model_name.clone(), segments_json);

    // Emission du texte final comme un segment unique
    app.emit("transcription_progress", serde_json::json!({
        "percent": 100,
        "segment": 1,
        "total": 1,
        "partial_text": text.trim(),
    })).ok();

    Ok(text.trim().to_string())
}

/// Transcription complète
///
/// Point d'entrée principal
/// 
/// # Arguments
/// * `audio_path` - Chemin vers le fichier audio source complet
/// * `app`        - Handle Tauri
/// * `state`      - État global de l'application
/// * `translate`  - Si `true`, traduit le résultat en anglais
///
/// # Returns
/// Le texte final transcrit
///
/// # Errors
/// * Si la transcription Whisper échoue
#[tauri::command]
pub async fn transcribe_audio(
    audio_path: String,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    translate: bool,
    language: String,
) -> Result<String, String> {
    // Verrou contre les transcriptions concurrentes
    {
        let mut flag = state.is_transcribing.lock()
            .map_err(|e| e.to_string())?;
        if *flag {
            // return Err("Une transcription est déjà en cours".to_string());
            return Err(err("error.audio.busy"));
        }
        *flag = true;
    } // flag libéré ici, les autres locks peuvent être pris librement

    // Un flag d'annulation NEUF pour chaque transcription :
    // les tâches d'un job annulé gardent leur ancien flag (à `true`) et ne peuvent
    // donc pas « repartir » quand un nouveau job démarre
    let cancel = Arc::new(AtomicBool::new(false));

    // Le verrou vit dans un bloc qui se termine AVANT le `.await` : un `MutexGuard`
    // n'est pas `Send` et ne doit jamais traverser un point d'attente
    let stored = state.cancel_flag.lock()
        .map(|mut current| *current = cancel.clone())
        .map_err(|e| e.to_string());

    let result = match stored {
        Ok(()) => transcribe_audio_inner(audio_path, app, state.clone(), translate, language, cancel).await,
        Err(e) => Err(e),
    };

    // Wrapper pour garantir que le flag est remis à false même en cas d'erreur
    *state.is_transcribing.lock()
        .map_err(|e| e.to_string())? = false;

    result
}

/// Corps de la transcription (voir `transcribe_audio`)
///
/// Pas de `#[tauri::command]` : cette fonction n'est appelée que depuis Rust
async fn transcribe_audio_inner(
    audio_path: String,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    translate: bool,
    language: String,
    cancel: Arc<AtomicBool>,
) -> Result<String, String> {
    // Charge le modèle (une seule fois, quel que soit le parallélisme)
    let engine = load_engine_async(&app).await?;

    // Durée totale du fichier
    let total_duration = get_duration(&audio_path, &app)
        .await?;

    // Lancement de transcribe_short pour les fichiers de moins de 60 secondes
    if total_duration < 60.0 {
        let n_threads = usable_threads(&app) as i32;

        return transcribe_short(&audio_path, app, state, engine, n_threads, translate, language, cancel)
            .await;
    }

    let (parallelism, threads_per_segment) = plan_parallelism(&app, engine.model_bytes);
    let selected_model = engine.model_name.clone();

    // Détection des silences
    let splits   = detect_splits(&audio_path, &app).await?;
    // Construction des segments
    let segments = build_segments(splits, total_duration, 30.0);
    let n_total  = segments.len();

    // Emission de la progression initiale
    app.emit("transcription_progress", serde_json::json!({
        "percent": 0,
        "segment": 0,
        "total": n_total,
    })).ok();

    // `Arc` pour partager sans recopier les chaînes entre toutes les tâches
    let audio_path_arc = Arc::new(audio_path.clone());
    let language_arc = Arc::new(language);

    // Segments restant à lancer, consommés au fur et à mesure
    let mut pending = segments.into_iter().enumerate();

    // Chaque tâche renvoie l'index de son segment et son résultat
    type TaskOutput = (usize, Result<(String, Vec<Segment>), String>);

    // Contrairement à un `JoinHandle` (qui détache la tâche quand on le lâche),
    // un `JoinSet` annule (abort) toutes ses tâches quand il est droppé
    let mut tasks: JoinSet<TaskOutput> = JoinSet::new();
    let mut results = Vec::with_capacity(n_total);

    // Bloc async : permet d'utiliser `?` à l'intérieur, puis de faire le ménage
    // (shutdown) une seule fois, quelle que soit la façon dont on en sort
    let outcome: Result<(), String> = async {
        loop {
            // Complète jusqu'à `parallelism` tâches en cours : jamais plus de N ffmpeg/Whisper
            // à la fois. Chaque tâche ne coûte qu'un `WhisperState`, pas un modèle entier
            while tasks.len() < parallelism {
                let Some((i, (start, end))) = pending.next() else { break };

                let engine_clone = engine.clone(); // copie du pointeur, pas du modèle

                // AppHandle est déjà un pointeur partagé en interne : clone() ne coûte rien
                let app_clone  = app.clone();
                let path_clone = audio_path_arc.clone();
                let lang_clone = language_arc.clone();
                let cancel_clone = cancel.clone();

                tasks.spawn(async move {
                    let result = transcribe_segment_async(
                        &path_clone,
                        start,
                        end - start,
                        i,
                        &app_clone,
                        engine_clone,
                        translate,
                        threads_per_segment,
                        cancel_clone,
                        &lang_clone,
                    ).await;

                    (i, result)
                });
            }

            // Attend la prochaine tâche terminée (None = plus aucune tâche en cours)
            let Some(joined) = tasks.join_next().await else { break };

            if cancel.load(Ordering::SeqCst) {
                return Err(err("error.audio.cancelled"));
            }

            let (i, result) = joined.map_err(|e| e.to_string())?;
            let (text, segs) = result?;

            let percent = ((results.len() + 1) as f64 / n_total as f64 * 100.0) as u32;

            app.emit("transcription_progress", serde_json::json!({
                "percent": percent,
                "segment": i + 1,
                "total": n_total,
                "partial_text": &text,
            })).ok();

            results.push((i, text, segs));
        }

        Ok(())
    }.await;

    // Annule les tâches restantes ET attend qu'elles se terminent, pour que leurs
    // états (et donc leur RAM) soient libérés avant qu'une nouvelle transcription démarre
    tasks.shutdown().await;
    outcome?;

    // Réassemblage final
    results.sort_by_key(|(i, _, _)| *i);

    // Concaténation finale
    let full_text = results
        .iter()
        .filter(|(_, t, _)| !t.is_empty())
        .map(|(_, t, _)| t.as_str())
        .collect::<Vec<_>>()
        .join(" ");

    // Assemblage des segments dans l'ordre
    let all_segments: Vec<&Segment> = results
        .iter()
        .flat_map(|(_, _, segs)| segs.iter())
        .collect();

    // Extraction du nom de fichier
    let filename = std::path::Path::new(&audio_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("inconnu")
        .to_string();

    // Sauvegarde dans l'historique
    let segments_json = serde_json::to_string(&all_segments).ok();
    let _ = save_transcription(state, filename, audio_path.clone(), full_text.trim().to_string(), selected_model, segments_json);

    Ok(full_text.trim().to_string())
}


/// Annule la transcription en cours
///
/// Lève le flag du job courant : les segments non démarrés s'arrêtent avant ffmpeg,
/// et ceux en cours sont interrompus par l'abort callback de Whisper
#[tauri::command]
pub fn cancel_transcription(state: tauri::State<'_, AppState>) {
    if let Ok(flag) = state.cancel_flag.lock() {
        flag.store(true, Ordering::SeqCst);
    }
}

/// Transcription temps réel
///
/// Transcit le texte en direct depuis un micro
/// 
/// # Arguments
/// * `app`        - Handle Tauri
/// * `audio_data` - Donnèes du micro
/// * `translate`  - Si `true`, traduit le résultat en anglais
/// * `prompt_tokens`  - Tokens du chunk précédent pour le contexte (peut être vide)
///
/// # Returns
/// Un tuple `(texte, tokens)` où `tokens` est à passer au prochain appel
///
/// # Errors
/// * Si la transcription Whisper échoue
#[tauri::command]
pub async fn transcribe_chunk(
    app: tauri::AppHandle,
    audio_data: Vec<u8>,
    translate: bool,
    prompt_tokens: Vec<i32>,
    language: String,
) -> Result<(String, Vec<i32>), String> {
    // Threads CPU autorisés par l'utilisateur
    let usable_threads = usable_threads(&app) as i32;

    // Même modèle que la transcription de fichiers : rien n'est rechargé ni dupliqué
    let engine = load_engine_async(&app).await?;

    // Sauvegarde le chunk dans un fichier temporaire
    let temp_dir = std::env::temp_dir();

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();

    let unique_id = ts ^ (&ts as *const _ as u128);

    // Fichier source webm
    let input_path = temp_dir.join(format!("chunk_input_{}.webm", unique_id));
    // Fichier WAV converti
    let output_path = temp_dir.join(format!("chunk_output_{}.wav", unique_id));

    std::fs::write(&input_path, &audio_data)
        .map_err(|e| e.to_string())?;

    // Nettoyage automatique
    let _guard = TempFiles::new(vec![input_path.clone(), output_path.clone()]);

    // Convertir en WAV 16kHz avec ffmpeg
    let input_str = input_path.to_str()
        //.ok_or("chemin invalide")?;
        .ok_or_else(|| err("error.audio.path"))?;
    let output_str = output_path.to_str()
        //.ok_or("chemin invalide")?;
        .ok_or_else(|| err("error.audio.path"))?;

    let audio_filters = audio_filters_realtime();

    let ffmpeg = app.shell()
        .sidecar("ffmpeg")
        .map_err(|e| e.to_string())?
        .args([
            "-i", input_str,
            "-ar", "16000",
            "-ac", "1",
            "-af", &audio_filters,
            "-y",
            output_str,
        ]);

    let output = ffmpeg.output()
        .await
        .map_err(|e| e.to_string())?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.lines()
            .filter(|l| l.contains("Error") || l.contains("Invalid"))
            .last()
            .unwrap_or("erreur inconnue");
        
        // return Err(format!("Erreur de conversion audio : {}", detail));
        return Err(err_detail("error.audio.conversion", detail));
    }

    // Lecture du WAV + inférence : plusieurs secondes de calcul pur, sans aucun
    // `.await`. Dans une fonction async, cela monopoliserait un thread du runtime
    // Tokio : on l'exécute donc dans le pool de threads bloquants
    let wav_path = output_path.clone();
    let (text, tokens) = tokio::task::spawn_blocking(move || {
        let samples = read_wav_samples(&wav_path)?;

        if samples.len() < MIN_SAMPLES {
            return Ok((String::new(), prompt_tokens));
        }

        // Configuration Greedy
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_language(Some(language.as_str()));
        params.set_print_progress(false);
        params.set_translate(translate);
        params.set_n_threads(usable_threads);

        // Injecter les tokens du chunk précédent comme contexte
        if !prompt_tokens.is_empty() {
            params.set_tokens(&prompt_tokens);
        }

        // Le mode live n'est pas annulable : pas de flag
        let output = run_whisper(&engine.ctx, params, &samples, None, 0)?;

        // Garder au plus les 64 derniers tokens pour ne pas surcharger le contexte
        let mut tokens = output.last_tokens;
        let excess = tokens.len().saturating_sub(64);
        tokens.drain(..excess);

        Ok::<(String, Vec<i32>), String>((output.text, tokens))
    })
    .await
    .map_err(|e| e.to_string())??;

    if !text.is_empty() {
        app.emit("transcription_chunk", &text)
            .map_err(|e| e.to_string())?;
    }

    Ok((text, tokens))
}
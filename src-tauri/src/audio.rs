use tauri::{Emitter, Manager};
use tauri_plugin_shell::ShellExt;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
use crate::settings::{get_selected_model, TranscriptionMode};
use crate::history::save_transcription;
use crate::errors::AppError;

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub struct Segment {
    pub t0: i64,   // début en centisecondes
    pub t1: i64,   // fin en centisecondes
    pub text: String,
}

/// Garde « une transcription est en cours »
///
/// `acquire` prend la place si elle est libre ; le `Drop` la libère. Le drapeau est donc
/// remis à `false` quelle que soit la sortie : `return`, `?`, ou même une panique
/// (le déroulement de la pile appelle les `Drop` au passage)
struct TranscriptionSlot<'a> {
    flag: &'a AtomicBool,
}

impl<'a> TranscriptionSlot<'a> {
    fn acquire(flag: &'a AtomicBool) -> Result<Self, AppError> {
        // « Si le drapeau vaut false, mets-le à true » en UNE opération indivisible :
        // deux appels simultanés ne peuvent pas réussir tous les deux
        flag.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map(|_| TranscriptionSlot { flag })
            .map_err(|_| AppError::TranscriptionBusy)
    }
}

impl Drop for TranscriptionSlot<'_> {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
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

/// Filtres ffmpeg appliqués aux fichiers (entiers ou découpés en segments)
///
/// `concat!` assemble les morceaux À LA COMPILATION : le résultat est une seule chaîne
/// stockée dans le binaire, sans allocation à chaque appel (contrairement à `join`)
const FILE_FILTERS: &str = concat!(
    "highpass=f=80,",  // Coupe les fréquences très basses
    "lowpass=f=8000,", // Coupe les très hautes fréquences
    "afftdn=nf=-25,",  // Réduction de bruit fréquentielle
    "acompressor=threshold=-20dB:ratio=4:attack=5:release=50,", // Homogénéise le volume de la voix
    "loudnorm",        // Normalisation du volume
);

/// Filtres du mode live : sans réduction de bruit (`afftdn`), trop coûteuse pour
/// des morceaux de quelques secondes qui doivent être traités au fil de l'eau
const REALTIME_FILTERS: &str = concat!(
    "highpass=f=80,",
    "lowpass=f=8000,",
    "acompressor=threshold=-20dB:ratio=4:attack=5:release=50,",
    "loudnorm",
);

/// Chemin unique dans le dossier temporaire du système
///
/// * le compteur atomique garantit l'unicité dans ce processus, même pour deux
///   appels simultanés (`fetch_add` lit et incrémente en une seule opération) ;
/// * l'identifiant du processus évite les collisions entre deux instances de l'appli.
fn unique_temp_path(prefix: &str, extension: &str) -> PathBuf {
    // `static` : une seule variable pour tout le programme, partagée par tous les threads
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();

    std::env::temp_dir().join(format!("papotext_{prefix}_{pid}_{n}.{extension}"))
}

/// Stratégie de décodage Whisper correspondant au mode choisi
///
/// Le `match` est exhaustif : si on ajoute un jour une variante à `TranscriptionMode`,
/// le code ne compilera plus tant qu'on ne l'aura pas traitée ici
fn sampling_strategy(mode: TranscriptionMode) -> SamplingStrategy {
    match mode {
        // 5 hypothèses explorées en parallèle, on garde la plus probable
        TranscriptionMode::Quality => SamplingStrategy::BeamSearch { beam_size: 5, patience: 1.0 },
        // Une seule hypothèse : à chaque étape, le token le plus probable
        TranscriptionMode::Fast => SamplingStrategy::Greedy { best_of: 1 },
    }
}

/// En dessous d'1 s d'audio (16 000 échantillons à 16 kHz), Whisper plante ou ne renvoie rien
const MIN_SAMPLES: usize = 16_000;

/// Nombre maximal de tokens tirés du vocabulaire personnalisé
///
/// Whisper ne garde que 224 tokens de « texte précédent » (la moitié de sa fenêtre de texte).
/// En live, le vocabulaire partage cette place avec la fin du chunk précédent :
/// 128 + 64 = 192, on reste en dessous
const MAX_VOCABULARY_TOKENS: usize = 128;

/// Tokens du chunk précédent gardés comme contexte en live
const LIVE_CONTEXT_TOKENS: usize = 64;

/// Convertit le vocabulaire personnalisé en tokens Whisper (vide = pas de vocabulaire)
///
/// Pourquoi des tokens plutôt que `FullParams::set_initial_prompt` ? Dans whisper-rs 0.16,
/// cette méthode fuit de la mémoire à chaque appel (`CString::into_raw` jamais libéré)
/// et panique si le texte contient un octet nul. `set_tokens` emprunte simplement un slice.
///
/// Une erreur de tokenisation n'est pas bloquante : on transcrit alors sans vocabulaire
fn vocabulary_tokens(ctx: &WhisperContext, vocabulary: &str) -> Vec<i32> {
    let vocabulary = vocabulary.trim();

    if vocabulary.is_empty() {
        return Vec::new();
    }

    // Espace initial : c'est ainsi que Whisper voit un texte qui suit d'autres mots
    // (même convention que l'implémentation Python d'OpenAI)
    let text = format!(" {vocabulary}");

    // ⚠ `max_tokens` doit être assez grand pour TOUT le texte : si whisper.cpp manque de
    // place, il renvoie `-nombre_de_tokens`, que whisper-rs 0.16 ne détecte pas (il ne teste
    // que `-1`) et qu'il transforme en longueur de vecteur gigantesque. Un token couvre
    // au moins un octet, donc la longueur en octets (+1 de marge) suffit toujours
    let mut tokens = ctx.tokenize(&text, text.len() + 1).unwrap_or_default();

    tokens.truncate(MAX_VOCABULARY_TOKENS);
    tokens
}

/// Garde les `n` derniers éléments d'un vecteur (tous s'il y en a moins)
fn keep_last(mut tokens: Vec<i32>, n: usize) -> Vec<i32> {
    let excess = tokens.len().saturating_sub(n);
    tokens.drain(..excess);
    tokens
}

/// « Texte précédent » envoyé à Whisper en live : le vocabulaire, puis la fin du chunk précédent
///
/// L'ordre compte : Whisper lit ce prompt comme ce qui a été dit juste avant, et si le
/// total dépassait sa limite, c'est le DÉBUT qu'il oublierait. La continuité de la phrase
/// en cours (le contexte) doit donc être à la fin, au plus près de l'audio
fn live_prompt(vocabulary: &[i32], context: Vec<i32>) -> Vec<i32> {
    let mut prompt = vocabulary.to_vec();
    prompt.extend(keep_last(context, LIVE_CONTEXT_TOKENS));
    prompt
}

/// Réglages de décodage communs à tous les segments d'une même transcription de fichier
///
/// Avant, chaque fonction recevait `mode`, `translate`, `language`… un par un et
/// construisait ses `FullParams` à la main, en double. Regroupés ici, ils voyagent
/// dans un seul `Arc` partagé entre les tâches
struct DecodingOptions {
    mode: TranscriptionMode,
    translate: bool,
    language: String,
    /// Vocabulaire personnalisé, déjà tokenisé (vide = aucun)
    prompt: Vec<i32>,
}

impl DecodingOptions {
    /// Paramètres Whisper prêts à l'emploi
    ///
    /// `FullParams<'_, '_>` : les paramètres EMPRUNTENT `self` (le slice de tokens).
    /// Le compilateur garantit donc qu'ils ne survivront pas à ces options : impossible
    /// de lancer Whisper avec un pointeur vers des tokens déjà libérés
    fn full_params(&self, n_threads: i32) -> FullParams<'_, '_> {
        let mut params = FullParams::new(sampling_strategy(self.mode));
        params.set_language(Some(&self.language)); // "auto" = détection automatique
        params.set_print_progress(false);          // Désactive les logs de progression
        params.set_temperature(0.0);               // Transcription déterministe
        params.set_translate(self.translate);      // Traduction en anglais si cochée
        params.set_n_threads(n_threads);           // Threads CPU utilisés

        if !self.prompt.is_empty() {
            params.set_tokens(&self.prompt);
        }

        params
    }
}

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
fn read_wav_samples(path: &Path) -> Result<Vec<f32>, AppError> {
    let mut reader = hound::WavReader::open(path)?;

    reader
        .samples::<i16>()
        .map(|s| s.map(|v| v as f32 / 32768.0))
        .collect::<Result<Vec<f32>, _>>()
        .map_err(AppError::from)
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
) -> Result<WhisperOutput, AppError> {
    if samples.len() < MIN_SAMPLES {
        return Ok(WhisperOutput::default());
    }

    if let Some(flag) = cancel {
        // Annulé avant même de commencer : inutile de lancer le calcul
        if flag.load(Ordering::SeqCst) {
            return Err(AppError::TranscriptionCancelled);
        }

        // SAFETY : `flag` est emprunté pour toute la durée de cette fonction,
        // donc il reste valide pendant tout l'appel à `full()` ci-dessous
        unsafe {
            params.set_abort_callback(Some(abort_trampoline));
            params.set_abort_callback_user_data(flag as *const AtomicBool as *mut c_void);
        }
    }

    let mut whisper_state = ctx.create_state()?;

    let result = whisper_state.full(params, samples);

    // Si on a été interrompu, `full()` renvoie une erreur générique : on la remplace
    if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
        return Err(AppError::TranscriptionCancelled);
    }
    result?;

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
) -> Result<PathBuf, AppError> {
    // Chemin du fichier converti
    let output = unique_temp_path("transcription", "wav");

    let output_str = output.to_str()
        .ok_or(AppError::InvalidTempPath)?
        .to_string();

    // Pipeline de filtres audio

    // Lance ffmpeg embarqué
    let ffmpeg = app.shell()
        .sidecar("ffmpeg")?
        .args([
            "-i", input,    // Fichier source (audio ou vidéo)
            "-vn",          // Ignore la piste vidéo : seul le son nous intéresse
            "-ar", "16000", // Fréquence d'échantillonnage 16000 Hz (requis par Whisper)
            "-ac", "1",     // Mono (1 canal)
            "-af", FILE_FILTERS, // Filtres audio
            "-y",           // Écrase si le fichier existe déjà
            &output_str,    // Fichier de sortie
        ]);

    let ffmpeg_result = ffmpeg.output()
        .await?;

    // Vérifier que ffmpeg a réussi
    if !ffmpeg_result.status.success() {
        let stderr = String::from_utf8_lossy(&ffmpeg_result.stderr);
        let detail = stderr.lines()
            .filter(|l| l.contains("Error") || l.contains("Invalid") || l.contains("No such file"))
            .last()
            .unwrap_or("erreur inconnue");

        return Err(AppError::Ffmpeg(detail.to_string()));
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
) -> Result<f64, AppError> {
    let result = app.shell()
        .sidecar("ffmpeg")?
        // `-vn` : sans lui, ffmpeg décoderait toute la vidéo juste pour mesurer sa durée
        .args(["-i", input, "-vn", "-f", "null", "-"])
        .output()
        .await?;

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

    Err(AppError::UnreadableDuration)
}

/// Durée maximale d'un segment : c'est la fenêtre native de Whisper (30 s).
/// Un segment plus long serait traité en plusieurs fenêtres SÉQUENTIELLES par un seul
/// état, donc sans profiter du parallélisme
const MAX_SEGMENT_SECS: f64 = 30.0;

/// Durée minimale visée avant de chercher un silence où couper :
/// évite une multitude de petits segments (chacun relance ffmpeg et Whisper)
const MIN_SEGMENT_SECS: f64 = 10.0;

/// Un dernier segment plus court que ça est fusionné avec le précédent
const MIN_TAIL_SECS: f64 = 1.0;

/// Détection des silences
///
/// # Arguments
/// * `input` - Chemin vers le fichier source
/// * `app`   - Handle Tauri pour accéder au sidecar ffmpeg
///
/// # Returns
/// Le milieu de chaque silence détecté (en secondes), trié
///
/// # Errors
/// Retourne une erreur si ffmpeg échoue
async fn detect_silences(
    input: &str,
    app: &tauri::AppHandle
) -> Result<Vec<f64>, AppError> {
    let result = app.shell()
        .sidecar("ffmpeg")?
        .args([
            "-i", input,
            "-vn", // Pas de décodage vidéo : on n'analyse que le son
            // Détection des silences
            "-af", "silencedetect=noise=-30dB:duration=0.5",
            "-f", "null",
            "-"
        ])
        .output()
        .await?;

    let stderr = String::from_utf8_lossy(&result.stderr);

    Ok(parse_silence_midpoints(&stderr))
}

/// Extrait le milieu de chaque silence de la sortie de `silencedetect`
///
/// ffmpeg écrit une ligne par fin de silence :
/// `[silencedetect @ 0x…] silence_end: 13.5 | silence_duration: 1.2`
/// Le milieu vaut donc `fin - durée / 2`. Couper au MILIEU du silence laisse un peu
/// de calme de chaque côté ; couper à sa fin (ancien code) collait la coupe au tout
/// début du mot suivant
///
/// Fonction pure (texte en entrée, nombres en sortie) : testable sans lancer ffmpeg
fn parse_silence_midpoints(stderr: &str) -> Vec<f64> {
    // Lit le nombre qui suit `key` dans la ligne, jusqu'au prochain `|`
    fn value_after(line: &str, key: &str) -> Option<f64> {
        line.split(key).nth(1)?
            .split('|').next()?
            .trim()
            .parse().ok()
    }

    let mut midpoints: Vec<f64> = stderr
        .lines()
        .filter_map(|line| {
            let end = value_after(line, "silence_end:")?;
            let duration = value_after(line, "silence_duration:")?;
            Some(end - duration / 2.0)
        })
        .collect();

    // `f64` n'implémente pas `Ord` (à cause de NaN, qui n'est ni plus petit ni plus
    // grand que rien) : `sort()` est donc refusé, `total_cmp` définit un ordre complet
    midpoints.sort_by(f64::total_cmp);

    midpoints
}

/// Construction des segments audio
///
/// Garantit des segments d'au plus `MAX_SEGMENT_SECS` (sauf la fusion d'une toute
/// petite fin). Dans chaque fenêtre `[début + MIN, début + MAX]`, on coupe sur le
/// DERNIER silence disponible (segments les plus longs possible, donc moins de
/// coupures). S'il n'y en a aucun (musique, bruit de fond, débit continu), on coupe
/// de force à `MAX` : un mot peut être tranché, mais sans cela tout le fichier
/// formait un seul segment, transcrit sans aucun parallélisme
///
/// # Arguments
/// * `cuts`  - Points de coupe candidats (milieux des silences), triés
/// * `total` - Durée totale du fichier
///
/// # Returns
/// Les segments de type Vec<(début, fin)>
fn build_segments(cuts: &[f64], total: f64) -> Vec<(f64, f64)> {
    if total <= 0.0 {
        return Vec::new();
    }

    let mut segments = Vec::new();
    let mut start = 0.0f64;

    // `peekable` permet de regarder le prochain candidat sans le consommer
    let mut candidates = cuts.iter()
        .copied()
        .filter(|&c| c > 0.0 && c < total)
        .peekable();

    while total - start > MAX_SEGMENT_SECS {
        let window_end = start + MAX_SEGMENT_SECS;
        let mut cut = None;

        // Parcourt les silences jusqu'à la fin de la fenêtre, en gardant le dernier
        // qui est assez loin du début. Ceux qui sont trop tôt sont simplement
        // consommés : `start` ne fait qu'avancer, ils ne serviront plus
        while let Some(&c) = candidates.peek() {
            if c > window_end {
                break;
            }
            candidates.next();

            if c >= start + MIN_SEGMENT_SECS {
                cut = Some(c);
            }
        }

        // Pas de silence utilisable : coupe forcée en fin de fenêtre
        let end = cut.unwrap_or(window_end);

        segments.push((start, end));
        start = end;
    }

    // Dernier segment (forcément ≤ MAX), ou fusion s'il est minuscule
    match segments.last_mut() {
        Some(prev) if total - start < MIN_TAIL_SECS => prev.1 = total,
        _ => segments.push((start, total)),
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
) -> Result<Arc<WhisperEngine>, AppError> {
    let selected_model = get_selected_model(app.clone())
        .unwrap_or_else(|_| "ggml-small.bin".to_string());

    let mut engine_lock = state.engine.lock()?;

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

    let model_bytes = std::fs::metadata(&model_path)?
        .len();

    let model_path_str = model_path.to_str()
        .ok_or(AppError::InvalidPath)?;

    let ctx = WhisperContext::new_with_params(
        model_path_str,
        WhisperContextParameters::default(),
    )?;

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
async fn load_engine_async(app: &tauri::AppHandle) -> Result<Arc<WhisperEngine>, AppError> {
    let app = app.clone();

    tokio::task::spawn_blocking(move || load_engine(&app, &app.state::<AppState>()))
        .await?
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
/// * `options`             - Réglages de décodage (mode, langue, traduction, vocabulaire)
/// * `threads_per_segment` - Nombre de threads CPU alloués à ce segment
/// * `cancel`              - Flag d'annulation du job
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
    options: Arc<DecodingOptions>,
    threads_per_segment: i32,
    cancel: Arc<AtomicBool>,
) -> Result<(String, Vec<Segment>), AppError> {
    // Inutile d'extraire le segment avec ffmpeg si la transcription est annulée
    if cancel.load(Ordering::SeqCst) {
        return Err(AppError::TranscriptionCancelled);
    }

    // Création du fichier temporaire
    let temp_path = unique_temp_path(&format!("segment{index}"), "wav");

    // Nettoyage automatique
    let _guard = TempFiles::new(vec![temp_path.clone()]);
    let temp_str = temp_path.to_str()
        .ok_or(AppError::InvalidPath)?
        .to_string();

    // Extraction du segment avec FFmpeg
    let ffmpeg_result = app.shell()
        .sidecar("ffmpeg")?
        .args([
            "-ss", &start.to_string(),    // Début du segment
            "-t",  &duration.to_string(), // Durée du segment
            "-i",  input,
            "-vn",                        // Ignore la piste vidéo
            "-ar", "16000",               // Conversion Whisper
            "-ac", "1",
            "-af", FILE_FILTERS,
            "-y",
            &temp_str,
        ])
        .output()
        .await?;

    if !ffmpeg_result.status.success() {
        let stderr = String::from_utf8_lossy(&ffmpeg_result.stderr);
        let detail = stderr.lines()
            .filter(|l| l.contains("Error") || l.contains("Invalid"))
            .last()
            .unwrap_or("erreur inconnue");

        return Err(AppError::Segment { segment: index + 1, detail: detail.to_string() });
    }

    let temp_path_clone = temp_path.clone();

    // Travail CPU-bound, évite de bloquer le runtime async Tokio
    // Pas de Mutex : le contexte est en lecture seule, chaque appel crée son propre état
    tokio::task::spawn_blocking(move || {
        let samples = read_wav_samples(&temp_path_clone)?;

        // `options` a été déplacé dans la closure : `params` peut l'emprunter sans souci
        let params = options.full_params(threads_per_segment);

        // Les timestamps Whisper sont relatifs au segment : on les décale de son début
        let output = run_whisper(&engine.ctx, params, &samples, Some(&cancel), (start * 100.0) as i64)?;

        Ok::<(String, Vec<Segment>), AppError>((output.text, output.segments))
    })
    .await?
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
/// * `options`        - Réglages de décodage (mode, langue, traduction, vocabulaire)
/// * `cancel`         - Flag d'annulation du job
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
    options: Arc<DecodingOptions>,
    cancel: Arc<AtomicBool>,
) -> Result<String, AppError> {
    // Conversion vers WAV 16kHz
    let converted_path = convert_to_wav_16k(audio_path, &app).await?;
    // Nettoyage automatique du fichier temporaire
    let _guard = TempFiles::new(vec![converted_path.clone()]);

    let converted_clone = converted_path.clone();
    let engine_clone = engine.clone();

    // Travail CPU-bound Whisper
    let text = tokio::task::spawn_blocking(move || {
        let samples = read_wav_samples(&converted_clone)?;

        let params = options.full_params(n_threads);

        let output = run_whisper(&engine_clone.ctx, params, &samples, Some(&cancel), 0)?;

        Ok::<(String, Vec<Segment>), AppError>((output.text, output.segments))
    })
    .await?;

    // déplie le Result interne (erreur de Whisper ou annulation)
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
) -> Result<String, AppError> {
    // Refuse tout de suite si une transcription tourne déjà. Le nom `_slot` (et non `_`)
    // garde la garde en vie jusqu'à la fin de la fonction : `let _ = ...` la détruirait
    // immédiatement, et la place serait libérée avant même d'avoir commencé
    let _slot = TranscriptionSlot::acquire(&state.is_transcribing)?;

    // Un flag d'annulation NEUF pour chaque transcription :
    // les tâches d'un job annulé gardent leur ancien flag (à `true`) et ne peuvent
    // donc pas « repartir » quand un nouveau job démarre
    let cancel = Arc::new(AtomicBool::new(false));

    // Le `MutexGuard` temporaire est détruit au `;` de cette instruction, donc AVANT
    // le `.await` : il n'est pas `Send` et ne doit jamais traverser un point d'attente
    *state.cancel_flag.lock()? = cancel.clone();

    transcribe_audio_inner(audio_path, app, state.clone(), translate, language, cancel).await
    // `_slot` est détruit ici : la place est libérée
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
) -> Result<String, AppError> {
    // Charge le modèle (une seule fois, quel que soit le parallélisme)
    let engine = load_engine_async(&app).await?;

    // Compromis vitesse / précision choisi par l'utilisateur (Qualité par défaut).
    // Plus de seuil caché sur la durée : un fichier de 31 min n'est pas plus difficile
    // à transcrire qu'un fichier de 29 min, il n'y a donc pas de raison de le dégrader
    let mode = crate::settings::get_transcription_mode(app.clone())
        .unwrap_or_default();

    // Vocabulaire personnalisé, tokenisé une seule fois pour tous les segments
    let vocabulary = crate::settings::get_custom_vocabulary(app.clone())
        .unwrap_or_default();

    // Un seul `Arc` partagé par toutes les tâches, au lieu de 4 paramètres recopiés
    let options = Arc::new(DecodingOptions {
        mode,
        translate,
        language,
        prompt: vocabulary_tokens(&engine.ctx, &vocabulary),
    });

    // Durée totale du fichier
    let total_duration = get_duration(&audio_path, &app)
        .await?;

    // Lancement de transcribe_short pour les fichiers de moins de 60 secondes
    if total_duration < 60.0 {
        let n_threads = usable_threads(&app) as i32;

        return transcribe_short(&audio_path, app, state, engine, n_threads, options, cancel)
            .await;
    }

    let (parallelism, threads_per_segment) = plan_parallelism(&app, engine.model_bytes);
    let selected_model = engine.model_name.clone();

    // Détection des silences
    let silences = detect_silences(&audio_path, &app).await?;
    // Construction des segments
    let segments = build_segments(&silences, total_duration);
    let n_total  = segments.len();

    // Emission de la progression initiale
    app.emit("transcription_progress", serde_json::json!({
        "percent": 0,
        "segment": 0,
        "total": n_total,
    })).ok();

    // `Arc` pour partager sans recopier le chemin entre toutes les tâches
    let audio_path_arc = Arc::new(audio_path.clone());

    // Segments restant à lancer, consommés au fur et à mesure
    let mut pending = segments.into_iter().enumerate();

    // Chaque tâche renvoie l'index de son segment et son résultat
    type TaskOutput = (usize, Result<(String, Vec<Segment>), AppError>);

    // Contrairement à un `JoinHandle` (qui détache la tâche quand on le lâche),
    // un `JoinSet` annule (abort) toutes ses tâches quand il est droppé
    let mut tasks: JoinSet<TaskOutput> = JoinSet::new();
    let mut results = Vec::with_capacity(n_total);

    // Bloc async : permet d'utiliser `?` à l'intérieur, puis de faire le ménage
    // (shutdown) une seule fois, quelle que soit la façon dont on en sort
    let outcome: Result<(), AppError> = async {
        loop {
            // Complète jusqu'à `parallelism` tâches en cours : jamais plus de N ffmpeg/Whisper
            // à la fois. Chaque tâche ne coûte qu'un `WhisperState`, pas un modèle entier
            while tasks.len() < parallelism {
                let Some((i, (start, end))) = pending.next() else { break };

                let engine_clone = engine.clone(); // copie du pointeur, pas du modèle

                // AppHandle est déjà un pointeur partagé en interne : clone() ne coûte rien
                let app_clone  = app.clone();
                let path_clone = audio_path_arc.clone();
                let options_clone = options.clone();
                let cancel_clone = cancel.clone();

                tasks.spawn(async move {
                    let result = transcribe_segment_async(
                        &path_clone,
                        start,
                        end - start,
                        i,
                        &app_clone,
                        engine_clone,
                        options_clone,
                        threads_per_segment,
                        cancel_clone,
                    ).await;

                    (i, result)
                });
            }

            // Attend la prochaine tâche terminée (None = plus aucune tâche en cours)
            let Some(joined) = tasks.join_next().await else { break };

            if cancel.load(Ordering::SeqCst) {
                return Err(AppError::TranscriptionCancelled);
            }

            let (i, result) = joined?;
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
) -> Result<(String, Vec<i32>), AppError> {
    // Threads CPU autorisés par l'utilisateur
    let usable_threads = usable_threads(&app) as i32;

    // Même modèle que la transcription de fichiers : rien n'est rechargé ni dupliqué
    let engine = load_engine_async(&app).await?;

    // Relu à chaque chunk (quelques microsecondes) : une modification dans les
    // Paramètres s'applique donc dès le chunk suivant
    let vocabulary = crate::settings::get_custom_vocabulary(app.clone())
        .unwrap_or_default();

    // Fichier source webm, puis WAV converti
    let input_path = unique_temp_path("chunk_input", "webm");
    let output_path = unique_temp_path("chunk_output", "wav");

    std::fs::write(&input_path, &audio_data)?;

    // Nettoyage automatique
    let _guard = TempFiles::new(vec![input_path.clone(), output_path.clone()]);

    // Convertir en WAV 16kHz avec ffmpeg
    let input_str = input_path.to_str()
        .ok_or(AppError::InvalidPath)?;
    let output_str = output_path.to_str()
        .ok_or(AppError::InvalidPath)?;


    let ffmpeg = app.shell()
        .sidecar("ffmpeg")?
        .args([
            "-i", input_str,
            "-ar", "16000",
            "-ac", "1",
            "-af", REALTIME_FILTERS,
            "-y",
            output_str,
        ]);

    let output = ffmpeg.output()
        .await?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.lines()
            .filter(|l| l.contains("Error") || l.contains("Invalid"))
            .last()
            .unwrap_or("erreur inconnue");
        
        return Err(AppError::Conversion(detail.to_string()));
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

        // Vocabulaire puis contexte du chunk précédent. Construit AVANT `params`,
        // qui va l'emprunter : il doit vivre au moins aussi longtemps que lui
        let prompt = live_prompt(&vocabulary_tokens(&engine.ctx, &vocabulary), prompt_tokens);

        // Configuration Greedy
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_language(Some(language.as_str()));
        params.set_print_progress(false);
        params.set_translate(translate);
        params.set_n_threads(usable_threads);

        // Injecter le vocabulaire et les tokens du chunk précédent comme contexte
        if !prompt.is_empty() {
            params.set_tokens(&prompt);
        }

        // Le mode live n'est pas annulable : pas de flag
        let output = run_whisper(&engine.ctx, params, &samples, None, 0)?;

        // Garder au plus les derniers tokens pour ne pas surcharger le contexte
        let tokens = keep_last(output.last_tokens, LIVE_CONTEXT_TOKENS);

        Ok::<(String, Vec<i32>), AppError>((output.text, tokens))
    })
    .await??;

    Ok((text, tokens))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_last_keeps_the_end() {
        assert_eq!(keep_last(vec![1, 2, 3, 4], 2), vec![3, 4]);
        assert_eq!(keep_last(vec![1, 2], 5), vec![1, 2]);
        assert_eq!(keep_last(Vec::new(), 3), Vec::<i32>::new());
    }

    #[test]
    fn live_prompt_puts_vocabulary_before_the_context() {
        let context: Vec<i32> = (100..200).collect();
        let prompt = live_prompt(&[1, 2, 3], context);

        // Vocabulaire en tête, puis seulement les 64 derniers tokens du contexte
        assert_eq!(&prompt[..3], &[1, 2, 3]);
        assert_eq!(prompt.len(), 3 + LIVE_CONTEXT_TOKENS);
        assert_eq!(prompt.last(), Some(&199));
    }

    #[test]
    fn live_prompt_without_vocabulary_is_just_the_context() {
        assert_eq!(live_prompt(&[], vec![7, 8]), vec![7, 8]);
    }

    #[test]
    fn temp_paths_are_unique_even_across_threads() {
        // 8 threads créent chacun 100 chemins en même temps : aucun doublon
        let handles: Vec<_> = (0..8)
            .map(|_| std::thread::spawn(|| {
                (0..100).map(|_| unique_temp_path("test", "wav")).collect::<Vec<_>>()
            }))
            .collect();

        let mut all: Vec<PathBuf> = handles.into_iter().flat_map(|h| h.join().unwrap()).collect();
        let total = all.len();
        all.sort();
        all.dedup();

        assert_eq!(all.len(), total);
    }

    #[test]
    fn only_one_transcription_slot_at_a_time() {
        let flag = AtomicBool::new(false);

        let first = TranscriptionSlot::acquire(&flag).unwrap();
        assert!(matches!(TranscriptionSlot::acquire(&flag), Err(AppError::TranscriptionBusy)));

        drop(first);
        assert!(TranscriptionSlot::acquire(&flag).is_ok());
    }

    #[test]
    fn slot_is_released_even_after_a_panic() {
        let flag = AtomicBool::new(false);

        // `catch_unwind` arrête la panique ici, pour pouvoir vérifier l'état ensuite
        let outcome = std::panic::catch_unwind(|| {
            let _slot = TranscriptionSlot::acquire(&flag).unwrap();
            panic!("plantage en pleine transcription");
        });

        assert!(outcome.is_err());
        assert!(!flag.load(Ordering::Acquire), "la place doit être libérée");
    }

    /// Vérifie qu'aucun segment ne dépasse la limite (hors fusion d'une fin minuscule)
    fn assert_max_len(segments: &[(f64, f64)]) {
        for &(start, end) in segments {
            assert!(
                end - start <= MAX_SEGMENT_SECS + MIN_TAIL_SECS,
                "segment trop long : {start} -> {end}"
            );
        }
    }

    #[test]
    fn no_silence_is_cut_every_30_seconds() {
        // Avant : un seul segment de 95 s, transcrit sans parallélisme
        let segments = build_segments(&[], 95.0);

        assert_eq!(segments, vec![(0.0, 30.0), (30.0, 60.0), (60.0, 90.0), (90.0, 95.0)]);
    }

    #[test]
    fn cuts_on_the_last_silence_of_each_window() {
        // Fenêtre [10, 30] : silences à 12 et 25 → on garde 25 (le dernier)
        // Fenêtre [35, 55] : 41 → coupe à 41
        // Fenêtre [51, 71] : 70 → coupe à 70, puis il reste 10 s
        let segments = build_segments(&[12.0, 25.0, 41.0, 70.0], 80.0);

        assert_eq!(segments, vec![(0.0, 25.0), (25.0, 41.0), (41.0, 70.0), (70.0, 80.0)]);
    }

    #[test]
    fn ignores_silences_too_close_to_the_segment_start() {
        // Le silence à 5 s donnerait un segment trop court : coupe forcée à 30 s
        let segments = build_segments(&[5.0], 50.0);

        assert_eq!(segments, vec![(0.0, 30.0), (30.0, 50.0)]);
    }

    #[test]
    fn long_gap_without_silence_never_exceeds_the_limit() {
        // Avant : un silence à 100 s donnait un premier segment de 100 s
        let segments = build_segments(&[100.0], 130.0);

        assert_max_len(&segments);
        assert_eq!(segments.first(), Some(&(0.0, 30.0)));
        assert_eq!(segments.last().map(|s| s.1), Some(130.0));
    }

    #[test]
    fn tiny_tail_is_merged_into_previous_segment() {
        let segments = build_segments(&[], 60.5);

        assert_eq!(segments, vec![(0.0, 30.0), (30.0, 60.5)]);
    }

    #[test]
    fn segments_cover_the_whole_file_without_gaps() {
        let silences = [11.0, 19.5, 33.0, 47.2, 58.0, 91.0, 140.0];
        let total = 175.0;
        let segments = build_segments(&silences, total);

        assert_eq!(segments.first().map(|s| s.0), Some(0.0));
        assert_eq!(segments.last().map(|s| s.1), Some(total));

        // Chaque segment commence exactement là où le précédent finit
        for pair in segments.windows(2) {
            assert_eq!(pair[0].1, pair[1].0);
        }

        assert_max_len(&segments);
    }

    #[test]
    fn empty_duration_gives_no_segment() {
        assert!(build_segments(&[], 0.0).is_empty());
    }

    #[test]
    fn parses_silence_midpoints_from_ffmpeg_output() {
        let stderr = "\
[silencedetect @ 0x1] silence_start: 12
[silencedetect @ 0x1] silence_end: 13.5 | silence_duration: 1.5
size=N/A time=00:01:00.00 bitrate=N/A
[silencedetect @ 0x1] silence_start: 40.25
[silencedetect @ 0x1] silence_end: 41.25 | silence_duration: 1";

        assert_eq!(parse_silence_midpoints(stderr), vec![12.75, 40.75]);
    }
}

use crate::errors::AppError;
/// Récupération du modèle sélectionné
/// 
/// # Arguments
/// * `app` - Handle Tauri
///
/// # Returns
/// Le modèle Whisper actuellement configuré par l'utilisateur
/// 
/// # Example
/// * ggml-base.bin
/// * ggml-small.bin
/// * ggml-large-v3.bin
///
/// # Errors
/// Si l'ouverture du store échoue
#[tauri::command]
pub fn get_selected_model(app: tauri::AppHandle) -> Result<String, AppError> {
    // Ouverture du store persistant
    let store = tauri_plugin_store::StoreBuilder::new(&app, "settings.json")
        .build()?;

    // Retourne le modèle sauvegardé, ou "ggml-small.bin" par défaut
    let model = store
        .get("selected_model")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_else(|| "ggml-small.bin".to_string());

    Ok(model)
}

/// Sauvegarde du modèle sélectionné
/// 
/// Sauvegarde lorsque l'utilisateur change
/// le modèle dans l'interface
/// 
/// # Arguments
/// * `app` - Handle Tauri
///
/// # Errors
/// * Si l'ouverture du store échoue
/// * Si la sauvegarde du modèle échoue
#[tauri::command]
pub fn set_selected_model(
    app: tauri::AppHandle, 
    model_name: String
) -> Result<(), AppError> {
    let store = tauri_plugin_store::StoreBuilder::new(&app, "settings.json")
        .build()?;

    store.set("selected_model", serde_json::Value::String(model_name));
    store.save()?;

    Ok(())
}

/// Récupération de la limite CPU
/// 
/// # Arguments
/// * `app` - Handle Tauri
///
/// # Returns
/// le pourcentage d'utilisation CPU 
/// configuré par l'utilisateur
/// 
/// # Examples
/// * 25  -> faible utilisation CPU
/// * 50  -> équilibré
/// * 75  -> performance élevée
/// * 100 -> utilisation maximale
/// 
/// # Errors
/// * Si l'ouverture du store échoue
#[tauri::command]
pub fn get_cpu_usage(app: tauri::AppHandle) -> Result<u32, AppError> {
    let store = tauri_plugin_store::StoreBuilder::new(&app, "settings.json")
        .build()?;

    let value = store
        .get("cpu_usage")
        .and_then(|v| v.as_u64()) // Conversion JSON en u64
        .unwrap_or(75) as u32; // Conversion finale en u32

    Ok(value)
}

/// Sauvegarde de la limite CPU
/// 
/// Sauvegarde le pourcentage CPU 
/// choisi par l'utilisateur
/// 
/// # Arguments
/// * `app`   - Handle Tauri
/// * `value` - Valeur de la limite CPU
/// 
/// # Example
/// ```text
/// set_cpu_usage(50)
/// ```
/// 
/// # Errors
/// * Si l'ouverture du store échoue
/// * Si la sauvegarde de la valeur échoue
#[tauri::command]
pub fn set_cpu_usage(
    app: tauri::AppHandle, 
    value: u32
) -> Result<(), AppError> {
    let store = tauri_plugin_store::StoreBuilder::new(&app, "settings.json")
        .build()?;

    store.set("cpu_usage", serde_json::Value::Number(value.into()));
    // Sauvegarde de la valeur CPU
    store.save()?;

    Ok(())
}

/// Retourne la RAM totale du système en mégaoctets
#[tauri::command]
pub fn get_total_ram_mb() -> u64 {
    use sysinfo::System;

    let mut sys = System::new_all();
    
    sys.refresh_memory();
    sys.total_memory() / (1024 * 1024) // à ajuster si total_memory() renvoie déjà des octets vs Ko selon la version
}

/// Compromis vitesse / précision des transcriptions de fichiers
///
/// Un `enum` plutôt qu'une `String` : impossible de stocker ou de recevoir une valeur
/// invalide (« qualiteé », « FAST »…), et un `match` sur ce type oblige à traiter
/// chaque variante (le compilateur signale celle qu'on aurait oubliée)
///
/// Les dérivations `Serialize` / `Deserialize` font la conversion avec le JSON :
/// `rename_all = "lowercase"` donne `"quality"` et `"fast"` côté frontend
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TranscriptionMode {
    /// Beam search (5 hypothèses) : meilleure précision, valeur par défaut
    #[default]
    Quality,
    /// Greedy (1 hypothèse) : nettement plus rapide, un peu moins précis
    Fast,
}

/// Récupération du mode de transcription
///
/// # Arguments
/// * `app` - Handle Tauri
///
/// # Returns
/// Le mode enregistré, ou `Quality` s'il est absent ou invalide
///
/// # Errors
/// * Si l'ouverture du store échoue
#[tauri::command]
pub fn get_transcription_mode(app: tauri::AppHandle) -> Result<TranscriptionMode, AppError> {
    let store = tauri_plugin_store::StoreBuilder::new(&app, "settings.json")
        .build()?;

    // `from_value` reconvertit le JSON stocké en enum. Une valeur inconnue (fichier
    // modifié à la main, ancienne version…) retombe sur le défaut au lieu de planter
    let mode = store
        .get("transcription_mode")
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();

    Ok(mode)
}

/// Sauvegarde du mode de transcription
///
/// # Arguments
/// * `app`  - Handle Tauri
/// * `mode` - `"quality"` ou `"fast"` côté frontend : Tauri refuse toute autre valeur
///
/// # Errors
/// * Si l'ouverture du store échoue
/// * Si la sauvegarde échoue
#[tauri::command]
pub fn set_transcription_mode(
    app: tauri::AppHandle,
    mode: TranscriptionMode,
) -> Result<(), AppError> {
    let store = tauri_plugin_store::StoreBuilder::new(&app, "settings.json")
        .build()?;

    let value = serde_json::to_value(mode)?;

    store.set("transcription_mode", value);
    store.save()?;

    Ok(())
}

/// Longueur maximale du vocabulaire personnalisé, en caractères
///
/// Whisper ne lit que les ~224 derniers tokens de son contexte : au-delà, le texte serait
/// de toute façon ignoré. Même valeur que `maxLength` côté front (VocabularyInput.jsx)
pub const MAX_VOCABULARY_CHARS: usize = 400;

/// Nettoie le vocabulaire saisi par l'utilisateur
///
/// * Les caractères de contrôle (retours à la ligne, tabulations, octet nul…) deviennent des
///   espaces. L'octet nul est le plus important : la chaîne finit en `CString` côté C,
///   et une `CString` ne peut pas en contenir
/// * Les espaces multiples sont fusionnés, ceux du début et de la fin supprimés
/// * Le résultat est tronqué à `MAX_VOCABULARY_CHARS` caractères (et non octets :
///   couper un « é » en plein milieu donnerait de l'UTF-8 invalide)
fn normalize_vocabulary(text: &str) -> String {
    let without_controls: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();

    without_controls
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_VOCABULARY_CHARS)
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// Récupération du vocabulaire personnalisé
///
/// Noms propres, termes techniques, sigles… que Whisper reçoit comme « texte précédent »
/// pour l'orienter vers la bonne orthographe
///
/// # Returns
/// Le vocabulaire enregistré, ou une chaîne vide s'il n'y en a pas
///
/// # Errors
/// * Si l'ouverture du store échoue
#[tauri::command]
pub fn get_custom_vocabulary(app: tauri::AppHandle) -> Result<String, AppError> {
    let store = tauri_plugin_store::StoreBuilder::new(&app, "settings.json")
        .build()?;

    // Re-nettoyé à la lecture : le fichier de réglages a pu être modifié à la main
    let vocabulary = store
        .get("custom_vocabulary")
        .and_then(|v| v.as_str().map(normalize_vocabulary))
        .unwrap_or_default();

    Ok(vocabulary)
}

/// Sauvegarde du vocabulaire personnalisé
///
/// # Returns
/// Le vocabulaire tel qu'il a été enregistré (nettoyé), pour que le front l'affiche
///
/// # Errors
/// * Si l'ouverture du store échoue
/// * Si la sauvegarde échoue
#[tauri::command]
pub fn set_custom_vocabulary(
    app: tauri::AppHandle,
    vocabulary: String,
) -> Result<String, AppError> {
    let store = tauri_plugin_store::StoreBuilder::new(&app, "settings.json")
        .build()?;

    let vocabulary = normalize_vocabulary(&vocabulary);

    // `.clone()` : `serde_json::Value::String` prend possession de la chaîne,
    // or on doit encore la renvoyer au front
    store.set("custom_vocabulary", serde_json::Value::String(vocabulary.clone()));
    store.save()?;

    Ok(vocabulary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_is_stored_as_lowercase_json_string() {
        assert_eq!(serde_json::to_value(TranscriptionMode::Quality).unwrap(), "quality");
        assert_eq!(serde_json::to_value(TranscriptionMode::Fast).unwrap(), "fast");
    }

    #[test]
    fn mode_is_read_back_from_json() {
        let mode: TranscriptionMode = serde_json::from_value("fast".into()).unwrap();
        assert_eq!(mode, TranscriptionMode::Fast);
    }

    #[test]
    fn unknown_mode_is_rejected_and_defaults_to_quality() {
        // Une valeur inconnue est une erreur de désérialisation…
        let parsed = serde_json::from_value::<TranscriptionMode>("turbo".into());
        assert!(parsed.is_err());

        // …et `get_transcription_mode` retombe alors sur la valeur par défaut
        assert_eq!(parsed.unwrap_or_default(), TranscriptionMode::Quality);
    }

    #[test]
    fn vocabulary_is_trimmed_and_flattened() {
        assert_eq!(
            normalize_vocabulary("  Papotext,\n\tWhisper   Tauri\0 ffmpeg  "),
            "Papotext, Whisper Tauri ffmpeg",
        );
        assert_eq!(normalize_vocabulary(" \n "), "");
    }

    #[test]
    fn vocabulary_is_truncated_on_characters_not_bytes() {
        // « é » occupe 2 octets : une coupe à l'octet près pourrait tomber au milieu
        let long = "é".repeat(MAX_VOCABULARY_CHARS + 10);
        let normalized = normalize_vocabulary(&long);

        assert_eq!(normalized.chars().count(), MAX_VOCABULARY_CHARS);
    }

    #[test]
    fn truncated_vocabulary_does_not_end_with_a_space() {
        let text = format!("{} mot", "a".repeat(MAX_VOCABULARY_CHARS - 1));
        assert!(!normalize_vocabulary(&text).ends_with(' '));
    }
}

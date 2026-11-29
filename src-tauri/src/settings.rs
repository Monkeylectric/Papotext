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
pub fn get_selected_model(app: tauri::AppHandle) -> Result<String, String> {
    // Ouverture du store persistant
    let store = tauri_plugin_store::StoreBuilder::new(&app, "settings.json")
        .build()
        .map_err(|e| e.to_string())?;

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
) -> Result<(), String> {
    let store = tauri_plugin_store::StoreBuilder::new(&app, "settings.json")
        .build()
        .map_err(|e| e.to_string())?;

    store.set("selected_model", serde_json::Value::String(model_name));
    store.save().map_err(|e| e.to_string())?;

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
pub fn get_cpu_usage(app: tauri::AppHandle) -> Result<u32, String> {
    let store = tauri_plugin_store::StoreBuilder::new(&app, "settings.json")
        .build()
        .map_err(|e| e.to_string())?;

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
/// ```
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
) -> Result<(), String> {
    let store = tauri_plugin_store::StoreBuilder::new(&app, "settings.json")
        .build()
        .map_err(|e| e.to_string())?;

    store.set("cpu_usage", serde_json::Value::Number(value.into()));
    // Sauvegarde de la valeur CPU
    store.save().map_err(|e| e.to_string())?;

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
pub fn get_transcription_mode(app: tauri::AppHandle) -> Result<TranscriptionMode, String> {
    let store = tauri_plugin_store::StoreBuilder::new(&app, "settings.json")
        .build()
        .map_err(|e| e.to_string())?;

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
) -> Result<(), String> {
    let store = tauri_plugin_store::StoreBuilder::new(&app, "settings.json")
        .build()
        .map_err(|e| e.to_string())?;

    let value = serde_json::to_value(mode).map_err(|e| e.to_string())?;

    store.set("transcription_mode", value);
    store.save().map_err(|e| e.to_string())?;

    Ok(())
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
}

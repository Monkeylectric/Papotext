use tauri_plugin_updater::UpdaterExt;
use crate::errors::AppError;

#[tauri::command]
pub async fn check_update(app: tauri::AppHandle) -> Result<Option<String>, AppError> {
    let update = app.updater()?
        .check()
        .await?;

    Ok(update.map(|u| u.version.to_string()))
}
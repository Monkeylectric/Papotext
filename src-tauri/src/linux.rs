//! Réglages propres à Linux
//!
//! Ce module n'est compilé que sous Linux (`#[cfg(target_os = "linux")]` dans lib.rs) :
//! sur Windows et macOS, il n'existe tout simplement pas dans le binaire.

use tauri::Manager;
use webkit2gtk::glib::prelude::Cast;
use webkit2gtk::{
    PermissionRequestExt, SettingsExt, UserMediaPermissionRequest,
    UserMediaPermissionRequestExt, WebViewExt,
};

/// Autorise le micro dans la webview Linux, pour le mode live
///
/// Sous Linux, Tauri affiche l'interface avec WebKitGTK. Contrairement aux webviews de
/// Windows et macOS, elle désactive `getUserMedia` par défaut, et refuse toute demande
/// d'accès au micro tant que l'application ne répond pas elle-même au signal
/// `permission-request`.
///
/// Seules les demandes portant uniquement sur le micro sont acceptées : une demande de
/// caméra (que Papotext n'utilise pas) garde le comportement par défaut, c'est-à-dire un refus.
pub fn allow_microphone(app: &tauri::App) -> tauri::Result<()> {
    let Some(window) = app.get_webview_window("main") else {
        return Ok(());
    };

    window.with_webview(|webview| {
        let view = webview.inner();

        if let Some(settings) = view.settings() {
            settings.set_enable_media_stream(true);
        }

        // Le gestionnaire renvoie `true` s'il a traité la demande, `false` pour laisser
        // WebKit appliquer son comportement par défaut
        view.connect_permission_request(|_, request| {
            match request.downcast_ref::<UserMediaPermissionRequest>() {
                Some(media) if media.is_for_audio_device() && !media.is_for_video_device() => {
                    request.allow();
                    true
                }
                _ => false,
            }
        });
    })
}

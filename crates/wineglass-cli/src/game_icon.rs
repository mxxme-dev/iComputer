//! Native icon for directly launched IPA or app bundles. No file is reopened.
#[allow(dead_code)]
#[path = "../../wineglass-launcher/src/library.rs"]
mod ipa_library;
use wineglass_frameworks::AppContainer;
use wineglass_graphics::window_identity;

pub fn configure(app: &AppContainer) {
    // The launcher already decoded its selected icon. Direct CLI execution uses
    // the same matcher and CgBI-aware decoder against the loaded bundle.
    let icon = if window_identity::has_game_icon(&app.id) {
        None
    } else {
        app.files.get("Info.plist").and_then(|manifest| {
            ipa_library::read_bundle_icon(
                manifest,
                app.files
                    .iter()
                    .map(|(name, bytes)| (name.as_str(), bytes.as_slice())),
            )
        })
    };
    window_identity::configure_bundle_identity(
        &app.id,
        icon.as_ref()
            .map(|icon| (icon.width, icon.height, icon.rgba.as_slice())),
    );
}

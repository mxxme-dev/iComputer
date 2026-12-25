//! Prepare the same bounded game identity for the runtime and log viewer.
use std::{path::Path, process::Command};

#[derive(Default)]
pub(crate) struct GameIdentity {
    #[cfg(windows)]
    id: String,
    #[cfg(windows)]
    icon: Option<String>,
}
impl GameIdentity {
    pub fn from_ipa(path: &Path) -> Self {
        #[cfg(windows)]
        {
            use crate::window_identity;
            let info = wineglass_launcher::read_ipa(path).ok();
            let key = info
                .as_ref()
                .map(|app| app.id.as_str())
                .filter(|id| !id.is_empty());
            Self {
                id: window_identity::game_id(key.unwrap_or(&path.to_string_lossy())),
                icon: info
                    .and_then(|app| app.icon)
                    .and_then(|icon| encode_icon(&icon)),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = path;
            Self::default()
        }
    }

    pub fn configure(&self, command: &mut Command) {
        #[cfg(windows)]
        {
            command.env(crate::window_identity::ID_ENV, &self.id);
            command.env_remove(crate::window_identity::ICON_ENV);
            if let Some(icon) = &self.icon {
                command.env(crate::window_identity::ICON_ENV, icon);
            }
        }
        #[cfg(not(windows))]
        let _ = command;
    }
}

#[cfg(windows)]
fn encode_icon(icon: &wineglass_launcher::AppIcon) -> Option<String> {
    crate::window_identity::encode_icon(icon.width, icon.height, &icon.rgba)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn stable_distinct_ids_and_bounded_icon() {
        let a = crate::window_identity::game_id("com.example.a");
        assert_eq!(a, crate::window_identity::game_id("com.example.a"));
        assert_ne!(a, crate::window_identity::game_id("com.example.b"));
        assert_ne!(a, crate::window_identity::LAUNCHER_ID);
        let icon = wineglass_launcher::AppIcon {
            width: 1,
            height: 1,
            rgba: vec![1, 2, 3, 255],
        };
        let encoded = encode_icon(&icon).unwrap();
        assert_eq!(
            encoded,
            "010203ff".repeat(crate::window_identity::SIDE.pow(2))
        );
    }
}

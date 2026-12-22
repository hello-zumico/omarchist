// Groups keybinds into the Keybinds page's category tabs.
//
// Omarchy splits its defaults by topic across
// `$OMARCHY_PATH/default/hypr/bindings/*.lua`, so a default bind's category
// comes from the file that declared it. Binds from the user's files and from
// `omarchist.lua` take the category of the Omarchy default with the same
// description (a rebind keeps its tab), and land in Custom otherwise.

use std::collections::HashMap;

use crate::system::keybinds::{Keybind, Origin};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    Apps,
    Windows,
    Workspaces,
    Media,
    Capture,
    Input,
    System,
    Custom,
}

impl Category {
    pub const ALL: [Category; 8] = [
        Category::Apps,
        Category::Windows,
        Category::Workspaces,
        Category::Media,
        Category::Capture,
        Category::Input,
        Category::System,
        Category::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Category::Apps => "Apps",
            Category::Windows => "Windows",
            Category::Workspaces => "Workspaces",
            Category::Media => "Media & brightness",
            Category::Capture => "Capture & clipboard",
            Category::Input => "Input",
            Category::System => "System",
            Category::Custom => "Custom",
        }
    }
}

/// The category of a default bind, from its declaring file and, where the
/// file mixes topics (`utilities.lua`, `tiling.lua`), its description.
fn of_default(bind: &Keybind) -> Category {
    let stem = bind
        .source
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let description = bind.description.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| description.contains(w));
    match stem {
        "applications" => Category::Apps,
        "media" => Category::Media,
        "clipboard" => Category::Capture,
        "dictation" | "input-method" | "jis" => Category::Input,
        _ if has(&["workspace", "scratchpad"])
            || (stem == "tiling" && bind.dispatcher.text().contains("workspace")) =>
        {
            Category::Workspaces
        }
        _ if has(&["volume", "brightness", "mute", "media", "player"]) => Category::Media,
        _ if has(&[
            "screenshot",
            "screenrecord",
            "screen record",
            "color picker",
            "clipboard",
        ]) =>
        {
            Category::Capture
        }
        "tiling" => Category::Windows,
        _ if has(&["window", "focus", "group", "monitor"]) => Category::Windows,
        _ => Category::System,
    }
}

/// One category per bind, in the same order as `binds`.
pub fn categorize(binds: &[Keybind]) -> Vec<Category> {
    let mut by_description: HashMap<&str, Category> = HashMap::new();
    for bind in binds.iter().filter(|b| b.origin == Origin::Default) {
        by_description
            .entry(bind.label())
            .or_insert_with(|| of_default(bind));
    }
    binds
        .iter()
        .map(|bind| {
            if bind.origin == Origin::Default {
                of_default(bind)
            } else {
                by_description
                    .get(bind.label())
                    .copied()
                    .unwrap_or(Category::Custom)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::system::keybinds::{BindOptions, BindStatus, Chord, Dispatcher};

    fn bind(description: &str, dispatcher: &str, origin: Origin, source: &str) -> Keybind {
        Keybind {
            seq: 0,
            chord: Chord::parse("SUPER + K").unwrap(),
            keys_raw: "SUPER + K".into(),
            description: description.into(),
            dispatcher: Dispatcher::Exec(dispatcher.into()),
            options: BindOptions::default(),
            origin,
            source: PathBuf::from(source),
            status: BindStatus::Active,
        }
    }

    const BINDINGS: &str = "/usr/share/omarchy/default/hypr/bindings";

    #[test]
    fn defaults_are_grouped_by_declaring_file() {
        let binds = [
            bind(
                "Terminal",
                "alacritty",
                Origin::Default,
                &format!("{BINDINGS}/applications.lua"),
            ),
            bind(
                "Close window",
                "x",
                Origin::Default,
                &format!("{BINDINGS}/tiling.lua"),
            ),
            bind(
                "Switch to workspace 1",
                "x",
                Origin::Default,
                &format!("{BINDINGS}/tiling.lua"),
            ),
            bind(
                "Volume up",
                "x",
                Origin::Default,
                &format!("{BINDINGS}/media.lua"),
            ),
            bind(
                "Copy",
                "x",
                Origin::Default,
                &format!("{BINDINGS}/clipboard.lua"),
            ),
            bind(
                "Screenshot",
                "x",
                Origin::Default,
                &format!("{BINDINGS}/utilities.lua"),
            ),
            bind(
                "Dictation",
                "x",
                Origin::Default,
                &format!("{BINDINGS}/dictation.lua"),
            ),
            bind(
                "Lock",
                "x",
                Origin::Default,
                &format!("{BINDINGS}/utilities.lua"),
            ),
            bind(
                "Other",
                "x",
                Origin::Default,
                "/usr/share/omarchy/default/hypr/other.lua",
            ),
        ];
        assert_eq!(
            categorize(&binds),
            vec![
                Category::Apps,
                Category::Windows,
                Category::Workspaces,
                Category::Media,
                Category::Capture,
                Category::Capture,
                Category::Input,
                Category::System,
                Category::System,
            ]
        );
    }

    #[test]
    fn user_binds_follow_the_default_they_replace() {
        let binds = [
            bind(
                "Terminal",
                "alacritty",
                Origin::Default,
                &format!("{BINDINGS}/applications.lua"),
            ),
            bind(
                "Terminal",
                "foot",
                Origin::Omarchist,
                "/home/u/.config/hypr/omarchist.lua",
            ),
            bind(
                "SSH",
                "ssh",
                Origin::User,
                "/home/u/.config/hypr/bindings.lua",
            ),
        ];
        assert_eq!(
            categorize(&binds),
            vec![Category::Apps, Category::Apps, Category::Custom]
        );
    }
}

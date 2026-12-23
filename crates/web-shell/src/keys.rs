//! The keyboard declaration used by web dispatch, help, and terminal pickers.
use serde::Serialize;
#[cfg(feature = "typescript")]
use ts_rs::TS;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "typescript", derive(TS))]
#[serde(rename_all = "snake_case")]
pub enum KeyAction {
    FocusQuery,
    Palette,
    Help,
    GoPrefix,
    GoNotices,
    GoCounterpart,
    Next,
    Previous,
    First,
    Last,
    Open,
    ToggleSelection,
    SelectVisible,
    CopyMenu,
    CopyDefault,
    CopyCommand,
    NextMatch,
    PreviousMatch,
    PanEarlier,
    PanLater,
    ZoomOut,
    ZoomIn,
    Close,
}
/// Where a shared binding acts. Timeline keys act only while focus is inside a
/// timeline; elsewhere the key keeps the browser's own meaning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "typescript", derive(TS))]
#[serde(rename_all = "snake_case")]
pub enum Place {
    Everywhere,
    Timeline,
}
#[derive(Clone, Copy, Debug, Serialize)]
#[cfg_attr(feature = "typescript", derive(TS))]
pub struct KeyBinding {
    pub key: &'static str,
    pub prefix: Option<&'static str>,
    pub ctrl: bool,
    pub action: KeyAction,
    /// Picker letters use Ctrl because bare letters enter the query.
    pub picker: Option<&'static str>,
    pub place: Place,
    pub label: &'static str,
}
macro_rules! binding {
    ($key:literal, $action:ident, $picker:expr, $label:literal) => {
        KeyBinding {
            key: $key,
            prefix: None,
            ctrl: false,
            action: KeyAction::$action,
            picker: $picker,
            place: Place::Everywhere,
            label: $label,
        }
    };
}
macro_rules! go {
    ($key:literal, $action:ident, $label:literal) => {
        KeyBinding {
            key: $key,
            prefix: Some("g"),
            ctrl: false,
            action: KeyAction::$action,
            picker: None,
            place: Place::Everywhere,
            label: $label,
        }
    };
}
macro_rules! timeline {
    ($key:literal, $action:ident, $label:literal) => {
        KeyBinding {
            key: $key,
            prefix: None,
            ctrl: false,
            action: KeyAction::$action,
            picker: None,
            place: Place::Timeline,
            label: $label,
        }
    };
}
pub const KEYS: &[KeyBinding] = &[
    binding!("/", FocusQuery, None, "Focus query"),
    binding!(":", Palette, None, "Actions palette"),
    KeyBinding {
        key: "k",
        prefix: None,
        ctrl: true,
        action: KeyAction::Palette,
        picker: None,
        place: Place::Everywhere,
        label: "Actions palette",
    },
    binding!("?", Help, None, "Key help"),
    binding!("g", GoPrefix, None, "Go to section (then a letter)"),
    go!("n", GoNotices, "Go to notices"),
    go!("o", GoCounterpart, "Go to this view in the other product"),
    binding!("j", Next, Some("Ctrl-j"), "Next item"),
    binding!("ArrowDown", Next, Some("ArrowDown"), "Next item"),
    binding!("k", Previous, Some("Ctrl-k"), "Previous item"),
    binding!("ArrowUp", Previous, Some("ArrowUp"), "Previous item"),
    go!("g", First, "First item"),
    binding!("G", Last, Some("Ctrl-Shift-g"), "Last item"),
    binding!(
        "Enter",
        Open,
        Some("Enter"),
        "Open focused item or enter its card"
    ),
    binding!("x", ToggleSelection, Some("Ctrl-x"), "Toggle selection"),
    binding!("*", SelectVisible, None, "Select visible items"),
    binding!("y", CopyMenu, Some("Ctrl-y"), "Copy menu"),
    binding!("Y", CopyDefault, Some("Ctrl-Shift-y"), "Copy default form"),
    KeyBinding {
        key: "c",
        prefix: Some("y"),
        ctrl: false,
        action: KeyAction::CopyCommand,
        picker: None,
        place: Place::Everywhere,
        label: "Copy CLI command",
    },
    binding!("n", NextMatch, Some("Ctrl-n"), "Next find match"),
    binding!(
        "N",
        PreviousMatch,
        Some("Ctrl-Shift-n"),
        "Previous find match"
    ),
    timeline!("ArrowLeft", PanEarlier, "Pan earlier"),
    timeline!("ArrowRight", PanLater, "Pan later"),
    timeline!("-", ZoomOut, "Zoom out"),
    timeline!("=", ZoomIn, "Zoom in"),
    binding!(
        "Escape",
        Close,
        Some("Escape"),
        "Close, leave a card and clear selection"
    ),
];
impl KeyBinding {
    pub fn web_key(&self) -> String {
        format!(
            "{}{}{}",
            self.prefix
                .map(|prefix| format!("{prefix} "))
                .unwrap_or_default(),
            if self.ctrl { "Ctrl-" } else { "" },
            self.key
        )
    }
}

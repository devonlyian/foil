pub(crate) mod adjustment;
pub(crate) mod comparison;
pub(crate) mod editor;
pub(crate) mod mixer;
pub(crate) mod timeline;
pub(crate) mod transport;
pub const VISUAL: &str = "Visual only · No audio or disk save";
pub const CAPTURE: &str = "Captured meters";
pub const UNSUPPORTED: &str = "Unavailable in this visual prototype";
pub const SAVED: &str = "Saved";
pub const DIRTY: &str = "Unsaved";
pub const VIEW: &str = "View";
pub const ARRANGE: &str = "Arrange";
pub const INSPECTOR: &str = "Inspector";
pub const OVERVIEW: &str = "Overview";
pub const CHANNEL_OVERVIEW: &str = "Channel Overview";
pub const MIX: &str = "Mix";
pub const EDIT: &str = "Edit";
pub const BROWSER: &str = "Browser";
pub const HISTORY: &str = "History";
pub const ASSISTANT: &str = "Assistant";
pub const UNDO: &str = "Undo";
pub const REDO: &str = "Redo";
pub const CLOSE_PANEL: &str = "Close panel";
pub const DARK: &str = "Dark theme";
pub const LIGHT: &str = "Light theme";
pub const SEARCH: &str = "Search instruments and effects";
pub const RETURN_TIMELINE: &str = "Return to timeline";
pub const NO_RESULTS: &str = "No matching devices. Try another device or track name.";
pub fn device_result(device: &str, channel: &str) -> String {
    format!("{device} · {channel}")
}
pub const DRAFT: &str = "Local draft · Not sent";
pub const SNAP: &str = "Snap 1/16";
pub const WORKSPACES: &str = "Mix   Master   Live";
pub const TOOLS: &str = "Range   Split   Quantize";
pub const FAILED: &str = "Edit unavailable. Check the selected targets and ranges.";

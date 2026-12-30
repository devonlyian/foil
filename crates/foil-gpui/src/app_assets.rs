use gpui_kit::{AssetSource, SharedString, assets::Assets, component::Icon};
use std::borrow::Cow;

gpui_kit::assets::icon_assets!(
    FoilIcons,
    [Power, PowerOff, Bookmark, Hash, Gauge, List, Clock]
);

macro_rules! studio_icons {
    ($($name:ident => $file:literal),* $(,)?) => {
        #[derive(Clone, Copy)]
        pub(crate) enum StudioIcon {
            $($name),*
        }

        impl StudioIcon {
            pub(crate) fn icon(self) -> Icon {
                Icon::empty().path(match self {
                    $(Self::$name => concat!("icons/studio/", $file, ".svg")),*
                })
            }
        }

        const STUDIO_ICONS: &[(&str, &[u8])] = &[
            $((
                concat!("icons/studio/", $file, ".svg"),
                include_bytes!(concat!("../assets/icons/studio/", $file, ".svg")),
            )),*
        ];
    };
}

studio_icons! {
    Range => "range",
    Pointer => "pointer",
    Split => "split",
    Eraser => "eraser",
    Pencil => "pencil",
    Snap => "snap",
    ZoomOut => "zoom-out",
    ZoomIn => "zoom-in",
    Undo => "undo",
    Redo => "redo",
    Layout => "layout",
    Caret => "caret",
    AddTrack => "add-track",
    ScrollLeft => "scroll-left",
    ScrollRight => "scroll-right",
    ScrollUp => "scroll-up",
    ScrollDown => "scroll-down",
    TrackHeight => "track-height",
    WaveformZoom => "waveform-zoom",
    Overflow => "overflow",
    Inspector => "inspector",
    Midi => "midi",
    ReturnToZero => "return-to-zero",
    Stop => "stop",
    Play => "play",
    Pause => "pause",
    Record => "record",
    Loop => "loop",
    Tempo => "tempo",
    Metronome => "metronome",
    Speaker => "speaker",
    SingleChannel => "single-channel",
    Console => "console",
    Folder => "folder",
    Instruments => "instruments",
    Effects => "effects",
    Files => "files",
    Pool => "pool",
    Assistant => "assistant",
    History => "history",
    Analysis => "analysis",
    Mastering => "mastering",
    Close => "close",
    Search => "search",
    Alert => "alert",
    Power => "power",
    InspectorEvent => "inspector-event",
    InspectorChannel => "inspector-channel",
    BrowserHome => "browser-home",
    AudioTrack => "audio-track",
    TrackMonitor => "track-monitor",
    Settings => "settings",
    Automation => "automation",
    Follow => "follow",
    TrackList => "track-list",
    Freeze => "freeze",
}

pub(crate) struct FoilAssets;

impl AssetSource for FoilAssets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        if path.starts_with("icons/studio/")
            && let Some(&(_, bytes)) = STUDIO_ICONS.iter().find(|&&(name, _)| name == path)
        {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        // Kit's default bundle reports missing paths as errors, not None.
        match FoilIcons.load(path)? {
            Some(icon) => Ok(Some(icon)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(FoilIcons.list(path)?);
        paths.extend(
            STUDIO_ICONS
                .iter()
                .map(|&(name, _)| name)
                .filter(|name| name.starts_with(path))
                .map(SharedString::from),
        );
        Ok(paths)
    }
}

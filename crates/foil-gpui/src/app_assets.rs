use gpui_kit::{AssetSource, SharedString, assets::Assets};
use std::borrow::Cow;

gpui_kit::assets::icon_assets!(
    FoilIcons,
    [
        Brackets,
        MousePointer2,
        Scissors,
        Eraser,
        LayoutGrid,
        PanelTop,
        Magnet,
        ZoomOut,
        ZoomIn,
        Power,
        PowerOff,
        SkipBack,
        Circle,
        Repeat,
        Info,
        Pencil,
        SlidersHorizontal,
        SlidersVertical,
        Piano,
        PanelRight,
        Metronome,
        Folder,
        Volume2,
        CircleAlert,
        Piano
    ]
);

pub(crate) struct FoilAssets;

impl AssetSource for FoilAssets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        // Kit's default bundle reports missing paths as errors, not None.
        match FoilIcons.load(path)? {
            Some(icon) => Ok(Some(icon)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(FoilIcons.list(path)?);
        Ok(paths)
    }
}

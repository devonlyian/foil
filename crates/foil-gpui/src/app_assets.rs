use gpui_kit::{AssetSource, SharedString, assets::Assets};
use std::borrow::Cow;

gpui_kit::assets::icon_assets!(MixerIcons, [Power, PowerOff]);

pub(crate) struct FoilAssets;

impl AssetSource for FoilAssets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        // Kit's default bundle reports missing paths as errors, not None.
        match MixerIcons.load(path)? {
            Some(icon) => Ok(Some(icon)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(MixerIcons.list(path)?);
        Ok(paths)
    }
}

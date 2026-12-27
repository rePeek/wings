use gpui_kit::assets::{Assets as DefaultAssets, icon_assets};
use gpui_kit::*;
use std::borrow::Cow;

icon_assets!(ExtraAssets, [GitFork, Pencil]);

pub(crate) struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraAssets.load(path)? {
            return Ok(Some(bytes));
        }
        DefaultAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = ExtraAssets.list(path)?;
        for item in DefaultAssets.list(path)? {
            if !paths.contains(&item) {
                paths.push(item);
            }
        }
        Ok(paths)
    }
}

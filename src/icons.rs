use gpui_kit::assets::__private::{AssetSource, GitFork, Pencil, Result, SharedString};
use std::borrow::Cow;

pub(crate) struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        for icon in [&GitFork, &Pencil] {
            if path == icon.0 {
                return Ok(Some(Cow::Borrowed(icon.1)));
            }
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = Vec::new();
        for icon in [&GitFork, &Pencil] {
            if icon.0.starts_with(path) {
                paths.push(SharedString::from(icon.0));
            }
        }
        for item in gpui_kit::assets::Assets.list(path)? {
            if !paths.contains(&item) {
                paths.push(item);
            }
        }
        Ok(paths)
    }
}

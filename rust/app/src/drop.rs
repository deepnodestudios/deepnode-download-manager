//! Ana pencereye bırakılan bağlantılar ve bağlantı listesi dosyaları.

use std::sync::atomic::AtomicBool;

use crate::view::find_urls;

/// Listeden dışarı dosya sürüklenirken pencerenin kendisi hedef sayılmaz.
pub static DRAGGING_OUT: AtomicBool = AtomicBool::new(false);
/// Bağlantı listesi en çok bu kadar büyük olabilir
const MAX_LIST: u64 = 4 << 20;

/// .url / .webloc kısayolunun ya da .txt/.json listesinin içindeki adresler.
pub(crate) fn urls_in_file(path: &str) -> Vec<String> {
    let known = [".url", ".webloc", ".txt", ".json"].iter().any(|ext| path.to_lowercase().ends_with(ext));
    if !known || std::fs::metadata(path).map_or(true, |m| m.len() > MAX_LIST) {
        return vec![];
    }
    let text = String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned();
    find_urls(&text)
}

#[cfg(windows)]
mod platform {
    use std::cell::Cell;
    use std::sync::atomic::Ordering::Relaxed;

    use windows::core::{implement, w, Ref, Result, HSTRING};
    use windows::Win32::Foundation::{HGLOBAL, HWND, POINTL};
    use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::Win32::System::Ole::{
        IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop, ReleaseStgMedium, CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY,
        DROPEFFECT_LINK, DROPEFFECT_NONE,
    };
    use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    use super::{urls_in_file, DRAGGING_OUT};
    use crate::view::{find_urls, on_ui};

    #[implement(IDropTarget)]
    struct Target {
        effect: Cell<DROPEFFECT>,
    }

    fn format(id: u16) -> FORMATETC {
        FORMATETC { cfFormat: id, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
    }

    /// Tarayıcıların bağlantı sürüklerken verdiği tür.
    fn url_format() -> u16 {
        unsafe { RegisterClipboardFormatW(w!("UniformResourceLocatorW")) as u16 }
    }

    fn has(data: &IDataObject, id: u16) -> bool {
        unsafe { data.QueryGetData(&format(id)) }.is_ok()
    }

    fn text_of(data: &IDataObject, id: u16) -> Option<String> {
        unsafe {
            let mut medium = data.GetData(&format(id)).ok()?;
            let memory: HGLOBAL = medium.u.hGlobal;
            let start = GlobalLock(memory) as *const u16;
            let text = (!start.is_null()).then(|| {
                let all = std::slice::from_raw_parts(start, GlobalSize(memory) / 2);
                String::from_utf16_lossy(all.split(|c| *c == 0).next().unwrap_or_default())
            });
            let _ = GlobalUnlock(memory);
            ReleaseStgMedium(&mut medium);
            text
        }
    }

    fn files_of(data: &IDataObject) -> Vec<String> {
        unsafe {
            let Ok(mut medium) = data.GetData(&format(CF_HDROP.0)) else { return vec![] };
            let list = HDROP(medium.u.hGlobal.0);
            let files = (0..DragQueryFileW(list, u32::MAX, None))
                .map(|index| {
                    let mut name = vec![0u16; DragQueryFileW(list, index, None) as usize + 1];
                    let len = DragQueryFileW(list, index, Some(&mut name)) as usize;
                    String::from_utf16_lossy(&name[..len])
                })
                .collect();
            ReleaseStgMedium(&mut medium);
            files
        }
    }

    impl IDropTarget_Impl for Target_Impl {
        fn DragEnter(&self, data: Ref<'_, IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
            let usable = !DRAGGING_OUT.load(Relaxed)
                && data.as_ref().is_some_and(|d| has(d, url_format()) || has(d, CF_UNICODETEXT.0) || has(d, CF_HDROP.0));
            // Tarayıcı bağlantıya yalnız "bağla" izni verebilir
            let allowed = unsafe { *effect };
            let chosen = match usable {
                true if allowed.contains(DROPEFFECT_COPY) => DROPEFFECT_COPY,
                true if allowed.contains(DROPEFFECT_LINK) => DROPEFFECT_LINK,
                _ => DROPEFFECT_NONE,
            };
            self.effect.set(chosen);
            unsafe { *effect = chosen };
            if chosen != DROPEFFECT_NONE {
                on_ui(|app| app.window.set_dropping(true));
            }
            Ok(())
        }

        fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
            unsafe { *effect = self.effect.get() };
            Ok(())
        }

        fn DragLeave(&self) -> Result<()> {
            on_ui(|app| app.window.set_dropping(false));
            Ok(())
        }

        fn Drop(&self, data: Ref<'_, IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
            unsafe { *effect = self.effect.get() };
            let usable = self.effect.get() != DROPEFFECT_NONE;
            let mut urls = vec![];
            if let Some(data) = data.as_ref().filter(|_| usable) {
                let text = text_of(data, url_format()).or_else(|| text_of(data, CF_UNICODETEXT.0));
                urls = find_urls(&text.unwrap_or_default());
                if urls.is_empty() {
                    urls = files_of(data).iter().flat_map(|f| urls_in_file(f)).collect();
                }
            }
            on_ui(move |app| {
                app.window.set_dropping(false);
                if usable {
                    app.add_urls(urls, "no_link_dropped");
                }
            });
            Ok(())
        }
    }

    pub fn accept_drops(window: isize) {
        let target: IDropTarget = Target { effect: Cell::new(DROPEFFECT_NONE) }.into();
        let result = unsafe { OleInitialize(None).and_then(|()| RegisterDragDrop(HWND(window as *mut _), &target)) };
        if let Err(e) = result {
            log::warn!("sürükle-bırak açılamadı: {e} {}", HSTRING::from(e.message()));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, STGMEDIUM, STGMEDIUM_0};
        use windows::Win32::System::Memory::{GlobalAlloc, GMEM_MOVEABLE};
        use windows::Win32::UI::Shell::SHCreateDataObject;

        /// Tarayıcının verdiği biçimde sürüklenen metin.
        #[test]
        fn dropped_text() {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                let data: IDataObject = SHCreateDataObject(None, None, None).unwrap();
                let text: Vec<u16> = "https://x.test/ş.zip\0artık".encode_utf16().collect();
                let memory = GlobalAlloc(GMEM_MOVEABLE, text.len() * 2).unwrap();
                std::ptr::copy_nonoverlapping(text.as_ptr(), GlobalLock(memory) as *mut u16, text.len());
                let _ = GlobalUnlock(memory);
                let medium = STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: memory }, ..Default::default() };
                data.SetData(&format(CF_UNICODETEXT.0), &medium, true).unwrap();
                assert!(has(&data, CF_UNICODETEXT.0));
                assert_eq!(text_of(&data, CF_UNICODETEXT.0).as_deref(), Some("https://x.test/ş.zip"));
                assert_eq!(text_of(&data, url_format()), None);
                assert!(files_of(&data).is_empty());
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    pub fn accept_drops(_window: isize) {}
}

pub use platform::accept_drops;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropped_files() {
        let dir = std::env::temp_dir().join(format!("ddm-drop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, text: &str| {
            std::fs::write(dir.join(name), text).unwrap();
            urls_in_file(&dir.join(name).to_string_lossy())
        };
        assert_eq!(write("a.url", "[InternetShortcut]\r\nURL=https://x.test/a.zip\r\n"), ["https://x.test/a.zip"]);
        assert_eq!(write("b.TXT", "https://x.test/1\nhttps://x.test/2"), ["https://x.test/1", "https://x.test/2"]);
        assert!(write("c.exe", "https://x.test/1").is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}

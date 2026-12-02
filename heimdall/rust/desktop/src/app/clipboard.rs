//! Copies plain text to the Windows clipboard (CF_UNICODETEXT).

pub fn set_text(owner: isize, text: &str) -> Result<(), String> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };
    const CF_UNICODETEXT: u32 = 13;
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    unsafe {
        if OpenClipboard(owner as _) == 0 {
            return Err("The clipboard is busy. Try again.".into());
        }
        let result = (|| {
            EmptyClipboard();
            let memory = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2);
            if memory.is_null() {
                return Err("Not enough memory to copy.".to_string());
            }
            let target = GlobalLock(memory) as *mut u16;
            if target.is_null() {
                return Err("Could not copy.".to_string());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), target, wide.len());
            GlobalUnlock(memory);
            // On success the clipboard owns the memory.
            if SetClipboardData(CF_UNICODETEXT, memory).is_null() {
                return Err("Could not copy.".to_string());
            }
            Ok(())
        })();
        CloseClipboard();
        result
    }
}

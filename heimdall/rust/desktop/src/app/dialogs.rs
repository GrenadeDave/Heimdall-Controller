//! Windows common item dialogs (IFileOpenDialog / IFileSaveDialog), owned by
//! the app window so they are modal to it. Cancel returns `Ok(None)`.

use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST,
    FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileDialog, IFileOpenDialog, IFileSaveDialog,
    IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::core::{HRESULT, HSTRING, Interface, w};

pub enum Kind<'a> {
    /// Pick a folder (mods folder).
    Folder,
    /// Open an existing JSON file.
    OpenJson,
    /// Save a JSON file with this default file name.
    SaveJson(&'a str),
}

fn init_com() {
    // The UI thread is normally already an STA (winit initialises OLE);
    // a mode mismatch is harmless here, so the result is ignored.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    }
}

fn cancelled(error: &windows::core::Error) -> bool {
    error.code() == HRESULT::from_win32(ERROR_CANCELLED.0)
}

fn configure(
    dialog: &IFileDialog,
    title: &str,
    folder: Option<&Path>,
    json: bool,
) -> windows::core::Result<()> {
    unsafe {
        dialog.SetTitle(&HSTRING::from(title))?;
        if json {
            let filters = [
                COMDLG_FILTERSPEC {
                    pszName: w!("Heimdall plans (*.json)"),
                    pszSpec: w!("*.json"),
                },
                COMDLG_FILTERSPEC {
                    pszName: w!("All files (*.*)"),
                    pszSpec: w!("*.*"),
                },
            ];
            dialog.SetFileTypes(&filters)?;
            dialog.SetDefaultExtension(w!("json"))?;
        }
        if let Some(folder) = folder.filter(|f| f.is_dir())
            && let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                &HSTRING::from(folder.as_os_str()),
                None,
            )
        {
            dialog.SetFolder(&item)?;
        }
    }
    Ok(())
}

fn result_path(dialog: &IFileDialog) -> windows::core::Result<PathBuf> {
    unsafe {
        let item = dialog.GetResult()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = name.to_string();
        CoTaskMemFree(Some(name.0 as *const _));
        Ok(PathBuf::from(
            path.map_err(|_| windows::core::Error::from_thread())?,
        ))
    }
}

/// Shows the dialog modal to `owner`. `Ok(None)` when the user cancels.
pub fn show(
    owner: isize,
    kind: Kind<'_>,
    title: &str,
    folder: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    init_com();
    let owner = HWND(owner as *mut _);
    let run = || -> windows::core::Result<PathBuf> {
        unsafe {
            let dialog: IFileDialog = match kind {
                Kind::Folder | Kind::OpenJson => {
                    let open: IFileOpenDialog =
                        CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
                    open.cast()?
                }
                Kind::SaveJson(_) => {
                    let save: IFileSaveDialog =
                        CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
                    save.cast()?
                }
            };
            let options = dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
            let options = match kind {
                Kind::Folder => options | FOS_PICKFOLDERS,
                Kind::OpenJson => options | FOS_FILEMUSTEXIST,
                Kind::SaveJson(_) => options | FOS_OVERWRITEPROMPT,
            };
            dialog.SetOptions(options)?;
            configure(&dialog, title, folder, !matches!(kind, Kind::Folder))?;
            if let Kind::SaveJson(name) = kind {
                dialog.SetFileName(&HSTRING::from(name))?;
            }
            dialog.Show(Some(owner))?;
            result_path(&dialog)
        }
    };
    match run() {
        Ok(path) => Ok(Some(path)),
        Err(error) if cancelled(&error) => Ok(None),
        Err(error) => Err(format!(
            "The Windows file dialog failed ({}).",
            error.code()
        )),
    }
}

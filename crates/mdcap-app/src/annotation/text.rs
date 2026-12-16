use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::*,
    },
    core::PCWSTR,
};

use mdcap_library::annotations::MAX_TEXT_BYTES;

const EDIT: i32 = 100;

struct Input<'a> {
    initial: &'a str,
    result: Option<String>,
    topmost: bool,
}

fn words(text: &str) -> impl Iterator<Item = u16> + '_ {
    text.encode_utf16().chain(std::iter::once(0))
}

// A Unicode dialog with a standard EDIT control. The dialog manager supplies tab and
// button handling and Windows owns the edit's IME composition and candidate window.
fn template() -> Vec<u32> {
    let mut data = Vec::<u16>::new();
    let bits = |n: u32| [n as u16, (n >> 16) as u16];
    data.extend(bits(
        WS_POPUP.0
            | WS_CAPTION.0
            | WS_SYSMENU.0
            | DS_MODALFRAME as u32
            | DS_CENTER as u32
            | DS_SETFONT as u32,
    ));
    data.extend([0, 0, 3, 0, 0, 244, 77, 0, 0]);
    data.extend(words("Annotation text"));
    data.push(9);
    data.extend(words("Segoe UI"));
    for (id, class, x, y, w, h, flags, title) in [
        (
            EDIT,
            0x81,
            8,
            9,
            228,
            34,
            WS_BORDER.0 | ES_MULTILINE as u32 | ES_AUTOVSCROLL as u32 | WS_VSCROLL.0,
            "",
        ),
        (IDOK.0, 0x80, 130, 52, 50, 16, BS_DEFPUSHBUTTON as u32, "OK"),
        (
            IDCANCEL.0,
            0x80,
            186,
            52,
            50,
            16,
            BS_PUSHBUTTON as u32,
            "Cancel",
        ),
    ] {
        if !data.len().is_multiple_of(2) {
            data.push(0);
        }
        data.extend(bits(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | flags));
        data.extend([0, 0, x, y, w, h, id as u16, 0xffff, class]);
        data.extend(words(title));
        data.push(0);
    }
    if !data.len().is_multiple_of(2) {
        data.push(0);
    }
    data.as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u32::from(pair[0]) | u32::from(pair[1]) << 16)
        .collect()
}

unsafe extern "system" fn dialog(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    // SAFETY: DialogBox is synchronous and the state stays alive through EndDialog.
    unsafe {
        match msg {
            WM_INITDIALOG => {
                let input = &*(l.0 as *const Input<'_>);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, l.0);
                // Like every overlay window, the prompt stays out of screen captures: a GPU
                // frame or GDI copy still being taken for the capture must not contain it.
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                let value: Vec<_> = words(input.initial).collect();
                let _ = SetDlgItemTextW(hwnd, EDIT, PCWSTR(value.as_ptr()));
                if input.topmost {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE,
                    );
                }
                1
            }
            WM_COMMAND if w.0 as u16 == IDOK.0 as u16 => {
                let mut buffer = vec![0; MAX_TEXT_BYTES + 2];
                let n = GetDlgItemTextW(hwnd, EDIT, &mut buffer) as usize;
                let value = String::from_utf16_lossy(&buffer[..n]).replace("\r\n", "\n");
                if value.len() > MAX_TEXT_BYTES {
                    let message: Vec<_> = words("The annotation text is too long.").collect();
                    let title: Vec<_> = words("Annotation text").collect();
                    MessageBoxW(
                        Some(hwnd),
                        PCWSTR(message.as_ptr()),
                        PCWSTR(title.as_ptr()),
                        MB_OK,
                    );
                } else {
                    let input = &mut *(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Input<'_>);
                    input.result = Some(value);
                    let _ = EndDialog(hwnd, 1);
                }
                1
            }
            WM_CLOSE => {
                let _ = EndDialog(hwnd, 0);
                1
            }
            WM_COMMAND if w.0 as u16 == IDCANCEL.0 as u16 => {
                let _ = EndDialog(hwnd, 0);
                1
            }
            _ => 0,
        }
    }
}

pub(crate) fn prompt(owner: Option<HWND>, initial: &str) -> Option<String> {
    let mut input = Input {
        initial,
        result: None,
        topmost: owner.is_none(),
    };
    let template = template();
    // SAFETY: The aligned template and input state live throughout the native modal loop.
    unsafe {
        let previous = GetForegroundWindow();
        let mut previous_pid = 0;
        let previous_thread = GetWindowThreadProcessId(previous, Some(&mut previous_pid));
        let module = GetModuleHandleW(None).ok()?;
        DialogBoxIndirectParamW(
            Some(module.into()),
            template.as_ptr().cast(),
            owner,
            Some(dialog),
            LPARAM((&mut input as *mut Input<'_>) as isize),
        );
        let current = GetForegroundWindow();
        let own_foreground = !current.0.is_null()
            && GetWindowThreadProcessId(current, None)
                == windows::Win32::System::Threading::GetCurrentThreadId();
        if owner.is_none()
            && (own_foreground || current.0.is_null())
            && IsWindow(Some(previous)).as_bool()
        {
            let mut pid = 0;
            if GetWindowThreadProcessId(previous, Some(&mut pid)) == previous_thread
                && pid == previous_pid
            {
                let _ = SetForegroundWindow(previous);
            }
        }
    }
    input.result
}

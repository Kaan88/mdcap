use windows::core::*;
use windows::Win32::Graphics::Dxgi::{Common::*, *};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

pub const CODECS: [(&str, GUID); 3] = [
    ("av1", MFVideoFormat_AV1),
    ("hevc", MFVideoFormat_HEVC),
    ("h264", MFVideoFormat_H264),
];

pub unsafe fn encoders(codec: GUID) -> Result<Vec<IMFActivate>> {
    let filter = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: codec,
    };
    enumerate(
        MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_HARDWARE,
        None,
        Some(&filter),
    )
}

unsafe fn enumerate(
    category: GUID,
    flags: MFT_ENUM_FLAG,
    input: Option<*const MFT_REGISTER_TYPE_INFO>,
    output: Option<*const MFT_REGISTER_TYPE_INFO>,
) -> Result<Vec<IMFActivate>> {
    let mut array = std::ptr::null_mut();
    let mut count = 0;
    MFTEnumEx(category, flags, input, output, &mut array, &mut count)?;
    let mut items = Vec::new();
    for i in 0..count {
        if let Some(a) = (*array.add(i as usize)).take() {
            items.push(a);
        }
    }
    CoTaskMemFree(Some(array.cast()));
    Ok(items)
}

pub unsafe fn string(a: &IMFAttributes, key: &GUID) -> Result<String> {
    let mut buf = vec![0; a.GetStringLength(key)? as usize + 1];
    a.GetString(key, &mut buf, None)?;
    Ok(wide(&buf))
}

pub fn wide(buf: &[u16]) -> String {
    String::from_utf16_lossy(&buf[..buf.iter().position(|&x| x == 0).unwrap_or(buf.len())])
}

unsafe fn attributes(a: &IMFAttributes) -> Result<()> {
    for i in 0..a.GetCount()? {
        let mut key = GUID::zeroed();
        a.GetItemByIndex(i, &mut key, None)?;
        let val = match a.GetItemType(&key)? {
            MF_ATTRIBUTE_GUID => format!("{:?}", a.GetGUID(&key)?),
            MF_ATTRIBUTE_UINT32 => a.GetUINT32(&key)?.to_string(),
            MF_ATTRIBUTE_UINT64 => a.GetUINT64(&key)?.to_string(),
            MF_ATTRIBUTE_STRING => string(a, &key)?,
            MF_ATTRIBUTE_BLOB => {
                let mut buf = vec![0; a.GetBlobSize(&key)? as usize];
                a.GetBlob(&key, &mut buf, None)?;
                format!("{buf:02x?}")
            }
            other => format!("type {other:?}"),
        };
        println!("  {key:?} = {val}");
    }
    Ok(())
}

pub unsafe fn active_hz(display: &DXGI_OUTPUT_DESC) -> Option<u32> {
    use windows::Win32::Graphics::Gdi::*;
    let mut mode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    EnumDisplaySettingsW(
        PCWSTR(display.DeviceName.as_ptr()),
        ENUM_CURRENT_SETTINGS,
        &mut mode,
    )
    .as_bool()
    .then_some(mode.dmDisplayFrequency)
}

pub unsafe fn decoders(guid: GUID) -> Result<Vec<IMFActivate>> {
    let filter = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: guid,
    };
    enumerate(
        MFT_CATEGORY_VIDEO_DECODER,
        MFT_ENUM_FLAG_ALL,
        Some(&filter),
        None,
    )
}
pub unsafe fn list() -> Result<()> {
    for (name, guid) in CODECS {
        let decoders = decoders(guid)?;
        let names = decoders
            .iter()
            .map(|a| string(a, &MFT_FRIENDLY_NAME_Attribute))
            .collect::<Result<Vec<_>>>()?;
        println!("{name} registered decoders: {names:?}");
        let acts = encoders(guid)?;
        println!("{name}: {} hardware encoder(s)", acts.len());
        for a in acts {
            println!(" {}", string(&a, &MFT_FRIENDLY_NAME_Attribute)?);
            attributes(&a)?;
        }
    }
    let f: IDXGIFactory1 = CreateDXGIFactory1()?;
    for i in 0.. {
        let Ok(adapter) = f.EnumAdapters1(i) else {
            break;
        };
        let desc = adapter.GetDesc1()?;
        println!(
            "GPU {i}: {} vendor={:04x} device={:04x} LUID={:x}:{:08x}",
            wide(&desc.Description),
            desc.VendorId,
            desc.DeviceId,
            desc.AdapterLuid.HighPart,
            desc.AdapterLuid.LowPart
        );
        for j in 0.. {
            let Ok(output) = adapter.EnumOutputs(j) else {
                break;
            };
            let desc = output.GetDesc()?;
            println!(
                " display {} desktop={:?} active_Hz={:?} (integer display mode)",
                wide(&desc.DeviceName),
                desc.DesktopCoordinates,
                active_hz(&desc)
            );
            let mut count = 0;
            output.GetDisplayModeList(
                DXGI_FORMAT_R8G8B8A8_UNORM,
                DXGI_ENUM_MODES(0),
                &mut count,
                None,
            )?;
            let mut modes = vec![DXGI_MODE_DESC::default(); count as usize];
            output.GetDisplayModeList(
                DXGI_FORMAT_R8G8B8A8_UNORM,
                DXGI_ENUM_MODES(0),
                &mut count,
                Some(modes.as_mut_ptr()),
            )?;
            for m in &modes[..count as usize] {
                println!(
                    "  {}x{} {}/{} Hz",
                    m.Width, m.Height, m.RefreshRate.Numerator, m.RefreshRate.Denominator
                );
            }
        }
    }
    Ok(())
}

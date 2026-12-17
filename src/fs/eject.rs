#[cfg(test)]
use crate::fs::drives::DRIVE_REMOTE;
use crate::fs::drives::{
    DRIVE_CDROM, DRIVE_FIXED, DRIVE_REMOVABLE, drive_letter, system_drive_letter, volume_is_usb,
};
use crate::model::location::WidePath;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_Status, CM_Get_Parent, CM_Request_Device_EjectW, CR_REMOVE_VETOED, CR_SUCCESS,
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, DN_REMOVABLE, HDEVINFO, SP_DEVICE_INTERFACE_DATA,
    SP_DEVINFO_DATA, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces,
    SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetDriveTypeW, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, FSCTL_UNLOCK_VOLUME, GUID_DEVINTERFACE_DISK,
    IOCTL_STORAGE_EJECT_MEDIA, IOCTL_STORAGE_GET_DEVICE_NUMBER, STORAGE_DEVICE_NUMBER,
};
use windows::core::PCWSTR;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EjectRoute {
    /// Removable media. A failed non-veto PnP request may use the volume eject IOCTLs.
    Removable,
    /// Fixed USB disk. PnP eject only; never lock or dismount the volume.
    PnpOnly,
    /// Optical disc drive or mounted ISO virtual drive. Eject media via read-only IOCTL.
    Optical,
}

/// Decide whether a volume may be ejected from its drive type and bus.
/// The system drive is refused by the caller before this runs.
pub(crate) fn classify_eject(drive_type: u32, is_usb: bool) -> Result<EjectRoute, &'static str> {
    if drive_type == DRIVE_REMOVABLE {
        Ok(EjectRoute::Removable)
    } else if drive_type == DRIVE_FIXED && is_usb {
        Ok(EjectRoute::PnpOnly)
    } else if drive_type == DRIVE_CDROM {
        Ok(EjectRoute::Optical)
    } else {
        Err("That drive cannot be ejected.")
    }
}

/// Ask Windows to safely remove a removable, optical/mounted-ISO, or USB volume.
/// Runs blocking device IOCTL and PnP calls. Callers must not be the UI thread.
pub fn eject_drive_root(root: &WidePath) -> Result<(), String> {
    let Some(letter) = drive_letter(root) else {
        return Err("That item is not a drive.".to_string());
    };
    if system_drive_letter() == Some(letter) {
        return Err("The system drive cannot be ejected.".to_string());
    }
    if matches!(letter, 'A' | 'B') {
        return Err("That drive cannot be ejected.".to_string());
    }
    let drive_type = drive_type_of(letter);
    let usb = drive_type == DRIVE_FIXED && volume_is_usb(root);
    let route = classify_eject(drive_type, usb).map_err(str::to_string)?;
    if route == EjectRoute::Optical {
        return eject_optical_via_ioctl(letter);
    }
    if let Some(dev) = disk_devinst_for_letter(letter) {
        match request_eject(dev) {
            Ok(()) => return Ok(()),
            Err(err) if err.veto || route == EjectRoute::PnpOnly => return Err(err.message),
            Err(_) => {}
        }
    }
    match route {
        EjectRoute::Removable => eject_via_ioctl(letter),
        EjectRoute::PnpOnly => Err("Windows could not find the device to eject.".to_string()),
        EjectRoute::Optical => unreachable!(),
    }
}

fn drive_type_of(letter: char) -> u32 {
    let path: Vec<u16> = format!("{letter}:\\\0").encode_utf16().collect();
    unsafe { GetDriveTypeW(PCWSTR(path.as_ptr())) }
}

struct EjectError {
    message: String,
    veto: bool,
}

fn request_eject(start: u32) -> Result<(), EjectError> {
    let target = nearest_removable_node(start).unwrap_or(start);
    let mut veto_type = Default::default();
    let mut veto_name = [0u16; 256];
    let rc =
        unsafe { CM_Request_Device_EjectW(target, Some(&mut veto_type), Some(&mut veto_name), 0) };
    if rc == CR_SUCCESS {
        return Ok(());
    }
    let name = wide_cstr(&veto_name);
    let message = if rc == CR_REMOVE_VETOED {
        if name.is_empty() {
            "Windows could not eject the drive because it is in use.".to_string()
        } else {
            format!("Windows could not eject the drive: {name}")
        }
    } else {
        format!("Windows could not eject the drive (code {}).", rc.0)
    };
    Err(EjectError {
        message,
        veto: rc == CR_REMOVE_VETOED,
    })
}

fn nearest_removable_node(start: u32) -> Option<u32> {
    let mut current = start;
    for _ in 0..8 {
        if node_is_removable(current) {
            return Some(current);
        }
        let mut parent = 0u32;
        let rc = unsafe { CM_Get_Parent(&mut parent, current, 0) };
        if rc != CR_SUCCESS || parent == 0 || parent == current {
            break;
        }
        current = parent;
    }
    None
}

fn node_is_removable(dev: u32) -> bool {
    let mut status = Default::default();
    let mut problem = Default::default();
    let rc = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, dev, 0) };
    rc == CR_SUCCESS && (status.0 & DN_REMOVABLE.0) != 0
}

fn disk_devinst_for_letter(letter: char) -> Option<u32> {
    let want = volume_device_number(letter)?;
    let set = unsafe {
        SetupDiGetClassDevsW(
            Some(&GUID_DEVINTERFACE_DISK),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
        .ok()?
    };
    let _guard = DevInfoGuard(set);
    let mut index = 0u32;
    loop {
        let mut iface = SP_DEVICE_INTERFACE_DATA {
            cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        if unsafe {
            SetupDiEnumDeviceInterfaces(set, None, &GUID_DEVINTERFACE_DISK, index, &mut iface)
        }
        .is_err()
        {
            break;
        }
        index += 1;
        let mut info = SP_DEVINFO_DATA {
            cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        let Some(path) = interface_path(set, &iface, &mut info) else {
            continue;
        };
        let path_z = {
            let mut w: Vec<u16> = path.encode_utf16().collect();
            w.push(0);
            w
        };
        let Ok(handle) = (unsafe {
            CreateFileW(
                PCWSTR(path_z.as_ptr()),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                Default::default(),
                None,
            )
        }) else {
            continue;
        };
        if handle.is_invalid() {
            continue;
        }
        let number = device_number(handle);
        unsafe {
            let _ = CloseHandle(handle);
        }
        if number == Some(want) {
            return Some(info.DevInst);
        }
    }
    None
}

fn interface_path(
    set: HDEVINFO,
    iface: &SP_DEVICE_INTERFACE_DATA,
    info: &mut SP_DEVINFO_DATA,
) -> Option<String> {
    let mut buf = vec![0u32; 512];
    let cb_size: u32 = if cfg!(target_pointer_width = "64") {
        8
    } else {
        6
    };
    buf[0] = cb_size;
    unsafe {
        SetupDiGetDeviceInterfaceDetailW(
            set,
            iface,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * std::mem::size_of::<u32>()) as u32,
            None,
            Some(info),
        )
        .ok()?;
    }
    let path =
        wide_cstr(unsafe { std::slice::from_raw_parts(buf.as_ptr().add(1).cast::<u16>(), 1020) });
    if path.is_empty() { None } else { Some(path) }
}

fn volume_device_number(letter: char) -> Option<(u32, u32)> {
    let handle = open_volume(letter, false)?;
    let number = device_number(handle);
    unsafe {
        let _ = CloseHandle(handle);
    }
    number
}

fn device_number(handle: HANDLE) -> Option<(u32, u32)> {
    let mut number = STORAGE_DEVICE_NUMBER::default();
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_GET_DEVICE_NUMBER,
            None,
            0,
            Some((&mut number as *mut STORAGE_DEVICE_NUMBER).cast()),
            std::mem::size_of::<STORAGE_DEVICE_NUMBER>() as u32,
            Some(&mut returned),
            None,
        )
        .is_ok()
    };
    if ok {
        Some((number.DeviceType, number.DeviceNumber))
    } else {
        None
    }
}

fn eject_optical_via_ioctl(letter: char) -> Result<(), String> {
    // Optical discs and mounted ISO virtual drives are read-only, so request read access only.
    let path: Vec<u16> = format!("\\\\.\\{letter}:\0").encode_utf16().collect();
    let handle = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
        .ok()
    };
    let Some(handle) = handle.filter(|h| !h.is_invalid()) else {
        return Err("LightCommander could not open the optical drive to eject it.".to_string());
    };
    let locked = ioctl_empty(handle, FSCTL_LOCK_VOLUME);
    if locked {
        let _ = ioctl_empty(handle, FSCTL_DISMOUNT_VOLUME);
    }
    let ejected = ioctl_empty(handle, IOCTL_STORAGE_EJECT_MEDIA);
    if locked {
        let _ = ioctl_empty(handle, FSCTL_UNLOCK_VOLUME);
    }
    unsafe {
        let _ = CloseHandle(handle);
    }
    if ejected {
        Ok(())
    } else {
        Err("Windows could not eject the optical drive or disc image.".to_string())
    }
}

fn eject_via_ioctl(letter: char) -> Result<(), String> {
    let Some(handle) = open_volume(letter, true) else {
        return Err("LightCommander could not open the drive to eject it.".to_string());
    };
    let locked = ioctl_empty(handle, FSCTL_LOCK_VOLUME);
    if !locked {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return Err("The drive is in use. Close files on it and try again.".to_string());
    }
    let _ = ioctl_empty(handle, FSCTL_DISMOUNT_VOLUME);
    let ejected = ioctl_empty(handle, IOCTL_STORAGE_EJECT_MEDIA);
    let _ = ioctl_empty(handle, FSCTL_UNLOCK_VOLUME);
    unsafe {
        let _ = CloseHandle(handle);
    }
    if ejected {
        Ok(())
    } else {
        Err("Windows could not eject the drive.".to_string())
    }
}

fn ioctl_empty(handle: HANDLE, code: u32) -> bool {
    let mut returned = 0u32;
    unsafe { DeviceIoControl(handle, code, None, 0, None, 0, Some(&mut returned), None).is_ok() }
}

fn open_volume(letter: char, write: bool) -> Option<HANDLE> {
    let path: Vec<u16> = format!("\\\\.\\{letter}:\0").encode_utf16().collect();
    let access = if write {
        FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0
    } else {
        0
    };
    let handle = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
        .ok()?
    };
    if handle.is_invalid() {
        None
    } else {
        Some(handle)
    }
}

fn wide_cstr(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

struct DevInfoGuard(HDEVINFO);
impl Drop for DevInfoGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = SetupDiDestroyDeviceInfoList(self.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_drive_eject_returns_before_device_io() {
        let Some(letter) = system_drive_letter() else {
            return;
        };
        let root = WidePath::from_str_lossless(&format!("{letter}:\\"));
        let err = eject_drive_root(&root).unwrap_err();
        assert!(err.contains("system drive"));
    }

    #[test]
    fn floppy_drive_letters_are_refused_before_device_io() {
        for letter in ['A', 'B'] {
            let root = WidePath::from_str_lossless(&format!("{letter}:\\"));
            let err = eject_drive_root(&root).unwrap_err();
            assert!(err.contains("cannot be ejected"));
        }
    }

    #[test]
    fn fixed_non_usb_is_refused_before_any_dismount() {
        let err = classify_eject(DRIVE_FIXED, false).unwrap_err();
        assert!(err.contains("cannot be ejected"));
        assert!(classify_eject(DRIVE_REMOTE, true).is_err());
        assert_eq!(
            classify_eject(DRIVE_REMOVABLE, false).unwrap(),
            EjectRoute::Removable
        );
        assert_eq!(
            classify_eject(DRIVE_FIXED, true).unwrap(),
            EjectRoute::PnpOnly
        );
        assert_eq!(
            classify_eject(DRIVE_CDROM, false).unwrap(),
            EjectRoute::Optical
        );
    }
}

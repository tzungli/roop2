//! The radio connection of this computer, where the audio takes that way.

use std::net::IpAddr;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Radio {
    pub signal_dbm: Option<i32>,
    pub speed_mbps: u32,
}

/// `None` if the network card with this address uses a cable, or on other systems than Windows.
#[cfg(not(windows))]
pub fn radio(_own: IpAddr) -> Option<Radio> {
    None
}

#[cfg(windows)]
pub fn radio(own: IpAddr) -> Option<Radio> {
    use windows::Win32::NetworkManagement::IpHelper::{ConvertInterfaceLuidToGuid, IP_ADAPTER_ADDRESSES_LH};
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    const IF_TYPE_IEEE80211: u32 = 71;
    let IpAddr::V4(own) = own.to_canonical() else { return None };
    let list = adapters()?;
    let mut at = list.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    // The list and all it points to is in the buffer
    while let Some(a) = unsafe { at.as_ref() } {
        at = a.Next;
        let mut address = a.FirstUnicastAddress;
        while let Some(u) = unsafe { address.as_ref() } {
            address = u.Next;
            let Some(s) = (unsafe { u.Address.lpSockaddr.as_ref() }).filter(|s| s.sa_family == AF_INET) else { continue };
            let ip = unsafe { (*std::ptr::from_ref(s).cast::<SOCKADDR_IN>()).sin_addr.S_un.S_addr };
            if ip.to_ne_bytes() != own.octets() {
                continue;
            }
            if a.IfType != IF_TYPE_IEEE80211 {
                return None;
            }
            let mut guid = Default::default();
            let known = unsafe { ConvertInterfaceLuidToGuid(&a.Luid, &mut guid) }.is_ok();
            let speed = if a.TransmitLinkSpeed == u64::MAX { 0 } else { a.TransmitLinkSpeed / 1_000_000 };
            return Some(Radio { signal_dbm: known.then(|| signal(&guid)).flatten(), speed_mbps: speed as u32 });
        }
    }
    None
}

/// The buffer consists of `u64` because the structures in it need their alignment.
#[cfg(windows)]
fn adapters() -> Option<Vec<u64>> {
    use windows::Win32::NetworkManagement::IpHelper::{GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST};
    use windows::Win32::Networking::WinSock::AF_INET;

    let mut size = 32 * 1024u32;
    for _ in 0..3 {
        let mut list = vec![0u64; size.div_ceil(8) as usize];
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        match unsafe { GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(list.as_mut_ptr().cast()), &mut size) } {
            0 => return Some(list),
            // ERROR_BUFFER_OVERFLOW, and `size` is what it needs
            111 => {}
            _ => return None,
        }
    }
    None
}

/// The library is loaded by hand because systems without Wi-Fi may lack it. The signal strength
/// alone is also given without the permission for the location, unlike the name of the network.
#[cfg(windows)]
fn signal(card: &windows::core::GUID) -> Option<i32> {
    use std::ffi::c_void;
    use windows::core::{s, w, GUID};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

    type Open = unsafe extern "system" fn(u32, *const c_void, *mut u32, *mut HANDLE) -> u32;
    type Close = unsafe extern "system" fn(HANDLE, *const c_void) -> u32;
    type Query = unsafe extern "system" fn(HANDLE, *const GUID, u32, *const c_void, *mut u32, *mut *mut c_void, *mut u32) -> u32;
    type Free = unsafe extern "system" fn(*const c_void);
    const RSSI: u32 = 0x1000_0102;

    unsafe {
        // Loading it again only counts it, and it stays loaded
        let library = LoadLibraryExW(w!("wlanapi.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let open: Open = std::mem::transmute(GetProcAddress(library, s!("WlanOpenHandle"))?);
        let close: Close = std::mem::transmute(GetProcAddress(library, s!("WlanCloseHandle"))?);
        let query: Query = std::mem::transmute(GetProcAddress(library, s!("WlanQueryInterface"))?);
        let free: Free = std::mem::transmute(GetProcAddress(library, s!("WlanFreeMemory"))?);
        let (mut version, mut wlan) = (0, HANDLE::default());
        if open(2, std::ptr::null(), &mut version, &mut wlan) != 0 {
            return None;
        }
        let (mut size, mut data) = (0, std::ptr::null_mut());
        let ok = query(wlan, card, RSSI, std::ptr::null(), &mut size, &mut data, std::ptr::null_mut()) == 0;
        let value = (ok && !data.is_null() && size >= 4).then(|| data.cast::<i32>().read_unaligned());
        if !data.is_null() {
            free(data);
        }
        close(wlan, std::ptr::null());
        value.filter(|v| (-120..0).contains(v))
    }
}

//! この PC から見えるネットワーク (居場所の判定に使う生の値) を取る。
//!
//! - ゲートウェイ・IPv4/接頭辞長は `GetAdaptersAddresses`。稼働中でゲートウェイのあるアダプタのうち
//!   `Ipv4Metric` が最小のもの (既定のルートに使われているもの) を選ぶ
//! - Wi-Fi の BSSID/SSID は `WlanQueryInterface`。Windows 11 24H2 以降は「デスクトップ アプリに
//!   位置情報へのアクセスを許可」が無いと ERROR_ACCESS_DENIED になる。取れなかった理由は `Observation.wifi` に残す
//! - 判定に使わなかったアダプタ (VPN など) も `Observation.others` に残す (管理画面の診断で見る)

use hatopo_core::{Observation, WifiState, normalize_mac};
use std::net::Ipv4Addr;

/// アダプタ 1 つ分 (選ぶ部分をテストするための素の値)。
#[derive(Clone, Debug, PartialEq)]
pub struct Adapter {
    /// アダプタの説明 (「Intel(R) Wi-Fi 6 AX201」や VPN の仮想アダプタの名前など)
    pub name: String,
    pub up: bool,
    pub if_type: u32,
    pub metric: u32,
    pub gateway: Option<Ipv4Addr>,
    /// (アドレス, 接頭辞長)
    pub ipv4: Option<(Ipv4Addr, u8)>,
}

/// ループバック・トンネル (VPN の一部・Teredo など) は場所を表さない。
const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
const IF_TYPE_TUNNEL: u32 = 131;

/// 居場所の判定に使うアダプタを選ぶ。稼働中・ゲートウェイあり・ループバックでもトンネルでもないもののうち
/// メトリック最小 (同じなら先に並んでいるもの)。
pub fn pick(adapters: &[Adapter]) -> Option<&Adapter> {
    adapters
        .iter()
        .filter(|a| a.up && a.gateway.is_some())
        .filter(|a| a.if_type != IF_TYPE_SOFTWARE_LOOPBACK && a.if_type != IF_TYPE_TUNNEL)
        .min_by_key(|a| a.metric)
}

/// 判定に使わなかった、稼働中で IPv4 のあるアダプタ (VPN など。ループバックは除く)。
/// `説明 10.20.0.5/24 gw 10.20.0.1` の形。
pub fn others(adapters: &[Adapter], picked: Option<&Adapter>) -> Vec<String> {
    adapters
        .iter()
        .filter(|a| a.up && a.if_type != IF_TYPE_SOFTWARE_LOOPBACK)
        .filter(|a| Some(*a) != picked)
        .filter_map(|a| {
            let (ip, len) = a.ipv4?;
            let gw = a.gateway.map_or("-".to_string(), |g| g.to_string());
            Some(format!("{} {ip}/{len} gw {gw}", a.name.trim()))
        })
        .collect()
}

/// 判定に使わなかったアダプタの IPv4 (`100.68.44.30/32`)。VPN のルールで在宅を見分けるのに使う。
pub fn other_ipv4(adapters: &[Adapter], picked: Option<&Adapter>) -> Vec<String> {
    adapters
        .iter()
        .filter(|a| a.up && a.if_type != IF_TYPE_SOFTWARE_LOOPBACK)
        .filter(|a| Some(*a) != picked)
        .filter_map(|a| a.ipv4.map(|(ip, len)| format!("{ip}/{len}")))
        .collect()
}

/// Wi-Fi の様子。
#[derive(Clone, Debug, PartialEq)]
pub enum Wifi {
    Connected {
        bssid: String,
        ssid: String,
    },
    State(WifiState),
    /// 無線のアダプタが無い (デスクトップ PC など)
    None,
}

/// 今の観測。取れなかった値は None (何も取れなくても止めない)。
pub fn observe() -> Observation {
    let mut o = Observation::default();
    let adapters = adapters();
    let picked = pick(&adapters);
    if let Some(a) = picked {
        o.gateway = a.gateway.map(|g| g.to_string());
        o.ipv4 = a.ipv4.map(|(ip, len)| format!("{ip}/{len}"));
    }
    o.others = others(&adapters, picked);
    o.other_ipv4 = other_ipv4(&adapters, picked);
    match wifi() {
        Wifi::Connected { bssid, ssid } => {
            o.bssid = normalize_mac(&bssid);
            o.ssid = Some(ssid).filter(|s| !s.is_empty());
        }
        Wifi::State(s) => o.wifi = Some(s),
        Wifi::None => {}
    }
    o
}

#[cfg(windows)]
fn adapters() -> Vec<Adapter> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN, SOCKET_ADDRESS};

    const ERROR_BUFFER_OVERFLOW: u32 = 111;

    unsafe fn v4(sa: &SOCKET_ADDRESS) -> Option<Ipv4Addr> {
        if sa.lpSockaddr.is_null() || (sa.iSockaddrLength as usize) < size_of::<SOCKADDR_IN>() {
            return None;
        }
        let sin = unsafe { &*(sa.lpSockaddr as *const SOCKADDR_IN) };
        if sin.sin_family != AF_INET {
            return None;
        }
        // S_addr はネットワークバイト順のまま入っている
        Some(Ipv4Addr::from(
            unsafe { sin.sin_addr.S_un.S_addr }.to_ne_bytes(),
        ))
    }

    let flags = GAA_FLAG_INCLUDE_GATEWAYS
        | GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER;
    // 8 バイト境界の領域を u64 で確保する (構造体の整列を満たすため)
    let mut size: u32 = 16 * 1024;
    let mut buf: Vec<u64>;
    let mut tries = 0;
    loop {
        buf = vec![0u64; (size as usize).div_ceil(8)];
        let r = unsafe {
            GetAdaptersAddresses(
                AF_INET as u32,
                flags,
                std::ptr::null(),
                buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                &mut size,
            )
        };
        if r == 0 {
            break;
        }
        tries += 1;
        if r != ERROR_BUFFER_OVERFLOW || tries >= 3 {
            return Vec::new();
        }
    }

    let mut out = Vec::new();
    let mut p = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !p.is_null() {
        let a = unsafe { &*p };
        let mut gateway = None;
        let mut g = a.FirstGatewayAddress;
        while !g.is_null() && gateway.is_none() {
            let ga = unsafe { &*g };
            gateway = unsafe { v4(&ga.Address) }.filter(|ip| !ip.is_unspecified());
            g = ga.Next;
        }
        let mut ipv4 = None;
        let mut u = a.FirstUnicastAddress;
        while !u.is_null() && ipv4.is_none() {
            let ua = unsafe { &*u };
            ipv4 = unsafe { v4(&ua.Address) }
                .filter(|ip| !ip.is_link_local())
                .map(|ip| (ip, ua.OnLinkPrefixLength.min(32)));
            u = ua.Next;
        }
        let name = if a.Description.is_null() {
            String::new()
        } else {
            let mut n = 0;
            while n < 256 && unsafe { *a.Description.add(n) } != 0 {
                n += 1;
            }
            String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(a.Description, n) })
        };
        out.push(Adapter {
            name,
            up: a.OperStatus == IfOperStatusUp,
            if_type: a.IfType,
            metric: a.Ipv4Metric,
            gateway,
            ipv4,
        });
        p = a.Next;
    }
    out
}

/// つながっている Wi-Fi の BSSID・SSID と、取れなかったときの理由。
#[cfg(windows)]
fn wifi() -> Wifi {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::NetworkManagement::WiFi::{
        WLAN_CONNECTION_ATTRIBUTES, WLAN_INTERFACE_INFO, WLAN_INTERFACE_INFO_LIST, WlanCloseHandle,
        WlanEnumInterfaces, WlanFreeMemory, WlanOpenHandle, WlanQueryInterface,
        wlan_interface_state_connected, wlan_intf_opcode_current_connection,
    };

    let mut negotiated = 0u32;
    let mut h: HANDLE = std::ptr::null_mut();
    const ERROR_ACCESS_DENIED: u32 = 5;
    if unsafe { WlanOpenHandle(2, std::ptr::null(), &mut negotiated, &mut h) } != 0 {
        // WLAN のサービスが無い (無線の無いデスクトップ PC など)
        return Wifi::None;
    }
    let mut result = Wifi::None;
    let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
    if unsafe { WlanEnumInterfaces(h, std::ptr::null(), &mut list) } == 0 && !list.is_null() {
        let n = unsafe { (*list).dwNumberOfItems } as usize;
        let first = unsafe { (*list).InterfaceInfo.as_ptr() };
        let infos: &[WLAN_INTERFACE_INFO] = unsafe { std::slice::from_raw_parts(first, n) };
        if !infos.is_empty() {
            result = Wifi::State(WifiState::Disconnected);
        }
        for info in infos
            .iter()
            .filter(|i| i.isState == wlan_interface_state_connected)
        {
            let mut size = 0u32;
            let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
            let r = unsafe {
                WlanQueryInterface(
                    h,
                    &info.InterfaceGuid,
                    wlan_intf_opcode_current_connection,
                    std::ptr::null(),
                    &mut size,
                    &mut data,
                    std::ptr::null_mut(),
                )
            };
            if r == ERROR_ACCESS_DENIED {
                result = Wifi::State(WifiState::Denied);
            }
            if r != 0 || data.is_null() {
                continue;
            }
            if size as usize >= size_of::<WLAN_CONNECTION_ATTRIBUTES>() {
                let c = unsafe { &*(data as *const WLAN_CONNECTION_ATTRIBUTES) };
                let assoc = &c.wlanAssociationAttributes;
                let b = assoc.dot11Bssid;
                let bssid = format!(
                    "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                    b[0], b[1], b[2], b[3], b[4], b[5]
                );
                let len = (assoc.dot11Ssid.uSSIDLength as usize).min(32);
                let ssid = String::from_utf8_lossy(&assoc.dot11Ssid.ucSSID[..len]).into_owned();
                // 位置情報が許可されていないと 0 埋めで返る版がある
                result = if b != [0u8; 6] {
                    Wifi::Connected { bssid, ssid }
                } else {
                    Wifi::State(WifiState::Denied)
                };
            }
            unsafe { WlanFreeMemory(data) };
            if matches!(result, Wifi::Connected { .. }) {
                break;
            }
        }
        unsafe { WlanFreeMemory(list as *const _) };
    }
    unsafe { WlanCloseHandle(h, std::ptr::null()) };
    result
}

#[cfg(not(windows))]
fn adapters() -> Vec<Adapter> {
    Vec::new()
}

#[cfg(not(windows))]
fn wifi() -> Wifi {
    Wifi::None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(up: bool, if_type: u32, metric: u32, gw: Option<[u8; 4]>) -> Adapter {
        Adapter {
            name: format!("nic{if_type}-{metric}"),
            up,
            if_type,
            metric,
            gateway: gw.map(Ipv4Addr::from),
            ipv4: Some((Ipv4Addr::new(192, 168, 1, 5), 24)),
        }
    }

    #[test]
    fn picks_lowest_metric_live_adapter_with_gateway() {
        let list = [
            a(true, 6, 25, Some([192, 168, 1, 1])),  // 有線
            a(true, 71, 35, Some([192, 168, 2, 1])), // 無線
            a(true, 6, 5, None),                     // Hyper-V など (ゲートウェイ無し)
            a(false, 6, 1, Some([10, 0, 0, 1])),     // 切断中
            a(true, IF_TYPE_TUNNEL, 1, Some([10, 8, 0, 1])),
            a(true, IF_TYPE_SOFTWARE_LOOPBACK, 1, Some([127, 0, 0, 1])),
        ];
        assert_eq!(
            pick(&list).and_then(|a| a.gateway),
            Some(Ipv4Addr::new(192, 168, 1, 1))
        );
    }

    #[test]
    fn nothing_usable_is_none() {
        assert_eq!(pick(&[]), None);
        assert_eq!(pick(&[a(true, 6, 1, None)]), None);
    }

    #[test]
    fn others_lists_live_adapters_except_picked_and_loopback() {
        let mut vpn = a(true, 6, 50, None);
        vpn.name = "Example VPN Adapter".into();
        vpn.ipv4 = Some((Ipv4Addr::new(10, 20, 0, 5), 24));
        let list = [
            a(true, 6, 25, Some([192, 168, 1, 1])),
            vpn,
            a(false, 6, 1, Some([10, 0, 0, 1])),
            a(true, IF_TYPE_SOFTWARE_LOOPBACK, 1, Some([127, 0, 0, 1])),
        ];
        assert_eq!(
            others(&list, pick(&list)),
            ["Example VPN Adapter 10.20.0.5/24 gw -"]
        );
        assert_eq!(other_ipv4(&list, pick(&list)), ["10.20.0.5/24"]);
    }

    /// 実機で取れること (値は環境次第なので、落ちないことと形だけ確かめる)。
    #[test]
    fn observe_runs_on_this_machine() {
        let o = observe();
        if let Some(ip) = &o.ipv4 {
            assert!(hatopo_core::subnet_of(ip).is_some(), "{ip}");
        }
        if let Some(b) = &o.bssid {
            assert_eq!(b.len(), 17, "{b}");
        }
    }
}

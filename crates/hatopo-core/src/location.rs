//! 場所と内線 (`locations.json`) と、各 PC の居場所の報告 (`status\where\<ユーザー>.json`)。
//!
//! - 利用者の HatoPo はネットワークの生の値 (ゲートウェイ・IPv4・Wi-Fi の BSSID) だけを書く
//! - どの場所かは読む側が `locations.json` の判定ルールで決める (ルールを直せば各 PC の更新を待たずに反映される)
//! - 判定の優先順: 名簿の端末に固定した場所 > BSSID > サブネット (長い接頭辞が先) > ゲートウェイ
//! - 履歴は残さない。今いる場所だけ

use crate::loft::{Lock, read_json, to_json, write_atomic};
use crate::model::normalize_name;
use crate::{Directory, Error, Origin, Result};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};

pub const LOCATIONS_FILE: &str = "locations.json";

/// 判定ルールの種類。並び順がそのまま判定の優先順。
/// VPN は「つないでいれば在宅」を表すので、家の Wi-Fi やルータより先に見る (v0.10.0 Ken 依頼)。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleKind {
    /// VPN などのアダプタの IPv4 がこの範囲にあれば当てはまる (例 Tailscale は 100.64.0.0/10)
    Vpn,
    Bssid,
    Subnet,
    Gateway,
}

impl RuleKind {
    pub const ALL: [RuleKind; 4] = [
        RuleKind::Vpn,
        RuleKind::Bssid,
        RuleKind::Subnet,
        RuleKind::Gateway,
    ];

    pub fn label_ja(self) -> &'static str {
        match self {
            RuleKind::Vpn => "VPN のアドレス",
            RuleKind::Bssid => "Wi-Fi (BSSID)",
            RuleKind::Subnet => "サブネット",
            RuleKind::Gateway => "ゲートウェイ",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub kind: RuleKind,
    pub value: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extension {
    pub number: String,
    /// 「加工場入口」など、どの電話かのメモ
    #[serde(default)]
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Location {
    pub id: String,
    /// 「本館 2F 加工場」など
    pub name: String,
    /// 画面の並び順 (小さい順。同じなら名前順)
    #[serde(default)]
    pub order: i32,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub extensions: Vec<Extension>,
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// 在宅の場所 (「今日の居場所」で在宅を選んだ人をここに出す)。1 つまで。無ければ組み込みの「在宅」の欄に出す
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub home: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Locations {
    /// 保存のたびに 1 増える。管理者 2 人が同時に直したときの検出に使う
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub locations: Vec<Location>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<NaiveDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<Origin>,
}

fn path(root: &Path) -> PathBuf {
    root.join(LOCATIONS_FILE)
}

impl Locations {
    /// 無ければ空 (版 0)。壊れていれば `Broken` (黙って空にすると、保存した瞬間に全部消える)。
    pub fn load(root: &Path) -> Result<Locations> {
        let p = path(root);
        if !p.exists() {
            return Ok(Locations::default());
        }
        read_json(&p)
    }

    /// 保存する。読んだときから他の人が保存していたら `Conflict`。成功したら保存後の内容を返す。
    pub fn save(&self, root: &Path, by: &Origin, now: NaiveDateTime) -> Result<Locations> {
        let mut next = self.clone();
        next.normalize()?;
        let p = path(root);
        let _lock = Lock::acquire(&p, "locations")?;
        let current = Locations::load(root)?;
        if current.revision != self.revision {
            return Err(Error::Conflict {
                id: LOCATIONS_FILE.into(),
                expected: self.revision,
                actual: current.revision,
            });
        }
        next.revision = current.revision + 1;
        next.updated_at = Some(now);
        next.updated_by = Some(by.clone());
        write_atomic(&p, &to_json(&next)?)?;
        Ok(next)
    }

    /// 在宅の場所に VPN のルールを足す (在宅の場所が無ければ「在宅」を作る)。戻り値はその場所の名前。
    /// 同じルールが既にあれば足さない。
    pub fn add_home_vpn_rule(&mut self, range: &str) -> String {
        if !self.locations.iter().any(|l| l.home) {
            let order = self.locations.iter().map(|l| l.order).max().unwrap_or(0) + 1;
            let id = self.next_id();
            self.locations.push(Location {
                id,
                name: "在宅".into(),
                order,
                home: true,
                ..Default::default()
            });
        }
        let l = self
            .locations
            .iter_mut()
            .find(|l| l.home)
            .expect("直前に在宅の場所を用意した");
        let rule = Rule {
            kind: RuleKind::Vpn,
            value: range.to_string(),
        };
        if !l.rules.contains(&rule) {
            l.rules.push(rule);
        }
        l.name.clone()
    }

    /// まだ使われていない ID (`loc-1`, `loc-2`, …)。
    pub fn next_id(&self) -> String {
        let used: HashSet<&str> = self.locations.iter().map(|l| l.id.as_str()).collect();
        (1..)
            .map(|n| format!("loc-{n}"))
            .find(|id| !used.contains(id.as_str()))
            .unwrap()
    }

    pub fn get(&self, id: &str) -> Option<&Location> {
        let id = id.trim().to_lowercase();
        self.locations.iter().find(|l| l.id == id)
    }

    /// 値をそろえ、誤りを弾く。並びは `order`・名前の順にする。
    pub fn normalize(&mut self) -> Result<()> {
        let mut ids = HashSet::new();
        let mut rules: BTreeMap<(RuleKind, String), String> = BTreeMap::new();
        for l in self.locations.iter_mut() {
            l.id = normalize_name(&l.id)?;
            l.name = l.name.trim().to_string();
            l.note = l.note.trim().to_string();
            if l.name.is_empty() {
                return Err(Error::Invalid("場所の名前が空です。".into()));
            }
            if !ids.insert(l.id.clone()) {
                return Err(Error::Invalid(format!(
                    "場所の ID「{}」が 2 回あります。",
                    l.id
                )));
            }
            for e in l.extensions.iter_mut() {
                e.number = e.number.trim().to_string();
                e.label = e.label.trim().to_string();
            }
            l.extensions.retain(|e| !e.number.is_empty());
            for r in l.rules.iter_mut() {
                r.value = normalize_rule(r.kind, &r.value)
                    .map_err(|msg| Error::Invalid(format!("「{}」の判定ルール: {msg}", l.name)))?;
                if let Some(other) = rules.insert((r.kind, r.value.clone()), l.name.clone()) {
                    return Err(Error::Invalid(format!(
                        "{}「{}」が「{other}」と「{}」の両方にあります。",
                        r.kind.label_ja(),
                        r.value,
                        l.name
                    )));
                }
            }
        }
        let homes: Vec<&str> = self
            .locations
            .iter()
            .filter(|l| l.home)
            .map(|l| l.name.as_str())
            .collect();
        if homes.len() > 1 {
            return Err(Error::Invalid(format!(
                "在宅の場所は 1 つだけにしてください (今は {})。",
                homes.join("・")
            )));
        }
        // VPN は BSSID・サブネットより先に見るので、社内のサブネットと重なると社内の人まで取ってしまう
        for (vk, vv) in rules.keys().filter(|(k, _)| *k == RuleKind::Vpn) {
            let Some((vnet, vlen)) = parse_cidr(vv) else {
                continue;
            };
            for ((sk, sv), place) in rules.iter().filter(|((k, _), _)| *k == RuleKind::Subnet) {
                let Some((snet, slen)) = parse_cidr(sv) else {
                    continue;
                };
                let len = vlen.min(slen);
                if network(vnet, len) == network(snet, len) {
                    return Err(Error::Invalid(format!(
                        "{}「{vv}」が「{place}」の{}「{sv}」と重なっています。社内の PC まで VPN と判定してしまうので、範囲を狭めてください。",
                        vk.label_ja(),
                        sk.label_ja(),
                    )));
                }
            }
        }
        self.locations
            .sort_by(|a, b| (a.order, &a.name).cmp(&(b.order, &b.name)));
        Ok(())
    }
}

/// VPN のルールに書ける一番広い範囲 (/8 より広いと、関係の無い PC まで在宅にしてしまう)。
pub const MIN_VPN_PREFIX: u8 = 8;

/// ルールの値を比べられる形にそろえる。誤りなら理由を返す。
pub fn normalize_rule(kind: RuleKind, value: &str) -> std::result::Result<String, String> {
    let v = value.trim();
    match kind {
        RuleKind::Gateway => v.parse::<IpAddr>().map(|ip| ip.to_string()).map_err(|_| {
            format!("ゲートウェイ「{v}」は IP アドレスではありません (例 192.168.12.1)。")
        }),
        RuleKind::Subnet => {
            let (ip, len) = parse_cidr(v).ok_or_else(|| {
                format!("サブネット「{v}」の書き方が誤っています (例 192.168.12.0/24)。")
            })?;
            Ok(format!("{}/{len}", network(ip, len)))
        }
        RuleKind::Vpn => {
            let (ip, len) = parse_cidr(v).ok_or_else(|| {
                format!(
                    "VPN のアドレス「{v}」の書き方が誤っています (範囲で書く。例 Tailscale は 100.64.0.0/10)。"
                )
            })?;
            if len < MIN_VPN_PREFIX {
                return Err(format!(
                    "VPN のアドレス「{v}」は範囲が広すぎます (/{MIN_VPN_PREFIX} 以上で書く。例 Tailscale は 100.64.0.0/10)。"
                ));
            }
            Ok(format!("{}/{len}", network(ip, len)))
        }
        RuleKind::Bssid => normalize_mac(v)
            .ok_or_else(|| format!("BSSID「{v}」の書き方が誤っています (例 aa:bb:cc:dd:ee:ff)。")),
    }
}

/// `a.b.c.d/n` を読む。
pub fn parse_cidr(s: &str) -> Option<(Ipv4Addr, u8)> {
    let (ip, len) = s.trim().split_once('/')?;
    let ip: Ipv4Addr = ip.trim().parse().ok()?;
    let len: u8 = len.trim().parse().ok()?;
    (len <= 32).then_some((ip, len))
}

fn mask(len: u8) -> u32 {
    if len == 0 { 0 } else { u32::MAX << (32 - len) }
}

fn network(ip: Ipv4Addr, len: u8) -> Ipv4Addr {
    Ipv4Addr::from(u32::from(ip) & mask(len))
}

/// VPN のアダプタのアドレスから、VPN のルールに書く範囲を見積もる。
/// Tailscale など CGNAT の範囲 (100.64.0.0/10) はその範囲、1 台分 (/31・/32) は /24、
/// /16 より広いものは /16、ほかはそのサブネット。
pub fn suggest_vpn_range(ipv4_cidr: &str) -> Option<String> {
    let (ip, len) = parse_cidr(ipv4_cidr)?;
    let cgnat = Ipv4Addr::new(100, 64, 0, 0);
    if network(ip, 10) == cgnat {
        return Some(format!("{cgnat}/10"));
    }
    // 1 台分は /24 に広げ、広すぎるもの (/16 より広い) は /16 に狭める
    let len = if len >= 31 { 24 } else { len.max(16) };
    Some(format!("{}/{len}", network(ip, len)))
}

/// `192.168.12.34/24` → `192.168.12.0/24`。読めなければ None。
pub fn subnet_of(ipv4_cidr: &str) -> Option<String> {
    let (ip, len) = parse_cidr(ipv4_cidr)?;
    Some(format!("{}/{len}", network(ip, len)))
}

/// `AA-BB-CC-DD-EE-FF` / `aabb.ccdd.eeff` / `aabbccddeeff` → `aa:bb:cc:dd:ee:ff`。
pub fn normalize_mac(s: &str) -> Option<String> {
    let hex: String = s
        .chars()
        .filter(|c| !matches!(c, ':' | '-' | '.' | ' '))
        .collect::<String>()
        .to_ascii_lowercase();
    if hex.len() != 12 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let parts: Vec<&str> = (0..6).map(|i| &hex[i * 2..i * 2 + 2]).collect();
    Some(parts.join(":"))
}

// ---------------------------------------------------------------------------
// 各 PC の居場所の報告
// ---------------------------------------------------------------------------

/// PC から見えるネットワーク。値が無いもの (有線で BSSID が無い等) は None。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    /// `192.168.12.34/24` の形
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv4: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bssid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssid: Option<String>,
    /// 利用者がトレイの「今日の居場所」で選んだ申告 (在宅・外出・会議・休み)。ネットワークの判定より優先 (Ken 決定 2026-12-12)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub away: Option<Away>,
    /// 申告が自動で外れる時刻 (在宅・休みはその日の終わり)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub away_until: Option<NaiveDateTime>,
    /// Wi-Fi の BSSID が取れなかった理由 (診断用。取れたとき・無線が無いときは None)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wifi: Option<WifiState>,
    /// 判定に使わなかったほかのアダプタ (VPN など)。`説明 192.168.10.5/24 gw 192.168.10.1` の形 (診断用)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<String>,
    /// 判定に使わなかったほかのアダプタの IPv4 (`100.68.44.30/32` の形)。VPN のルールで在宅を見分ける
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_ipv4: Vec<String>,
}

/// トレイで選ぶ「今日の居場所」。ネットワークに関わらずこの欄に出す。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Away {
    Home,
    Out,
    Meeting,
    Off,
}

impl Away {
    pub const ALL: [Away; 4] = [Away::Home, Away::Out, Away::Meeting, Away::Off];

    pub fn label_ja(self) -> &'static str {
        match self {
            Away::Home => "在宅",
            Away::Out => "外出中",
            Away::Meeting => "会議中",
            Away::Off => "休み",
        }
    }

    /// 管理者が場所を登録していないときに出す、組み込みの欄の ID (`loc-N` とは重ならない)。
    pub fn builtin_id(self) -> &'static str {
        match self {
            Away::Home => "home",
            Away::Out => "out",
            Away::Meeting => "meeting",
            Away::Off => "off",
        }
    }

    /// 組み込みの欄の ID なら、その申告。
    pub fn from_builtin_id(id: &str) -> Option<Away> {
        Away::ALL.into_iter().find(|a| a.builtin_id() == id)
    }
}

/// Wi-Fi の BSSID が取れなかった理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WifiState {
    /// 位置情報の許可が無い (Windows 11 24H2 以降)
    Denied,
    /// 無線はあるがつながっていない (有線でつないでいる)
    Disconnected,
}

impl WifiState {
    pub fn label_ja(self) -> &'static str {
        match self {
            WifiState::Denied => "取れない (位置情報の許可が無い)",
            WifiState::Disconnected => "無線は未接続",
        }
    }
}

/// `status\where\<ユーザー>.json`。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Whereabouts {
    pub user: String,
    pub host: String,
    /// HatoPo を終了したら false
    pub online: bool,
    #[serde(flatten)]
    pub net: Observation,
    /// 今の値 (PC・ネットワーク) になった時刻
    pub since: NaiveDateTime,
    /// 最後に書いた時刻 (最終確認)。HatoPo が動いている間は 15 分ごとに改める
    pub observed_at: NaiveDateTime,
}

impl Whereabouts {
    /// 最終確認から `stale_minutes` 以上たっている (スリープ・ログオフで終了を書けなかった人など)。
    /// `stale_minutes` は `Settings::location_stale_minutes` (ハートビート 2 回分)。
    pub fn is_stale(&self, now: NaiveDateTime, stale_minutes: u64) -> bool {
        now - self.observed_at >= chrono::Duration::minutes(stale_minutes as i64)
    }
}

/// 前に書いた内容と今の観測から、書くべき内容を返す。書かなくてよければ None。
/// 書くのは「初回・PC か値か online が変わった・前に書いてから `heartbeat_minutes` 以上」だけ (共有を叩きすぎない)。
/// `heartbeat_minutes` は `Settings::location_heartbeat_minutes` (既定 15 分。管理画面で変える Ken 決定 2026-12-12)。
pub fn next_whereabouts(
    prev: Option<&Whereabouts>,
    me: &Origin,
    net: &Observation,
    online: bool,
    now: NaiveDateTime,
    heartbeat_minutes: u64,
) -> Option<Whereabouts> {
    let same = prev.filter(|p| p.host == me.host && p.net == *net && p.online == online);
    if let Some(p) = same
        && now - p.observed_at < chrono::Duration::minutes(heartbeat_minutes as i64)
        // 時計を戻したとき (observed_at が未来) は書き直す
        && p.observed_at <= now
    {
        return None;
    }
    Some(Whereabouts {
        user: me.user.clone(),
        host: me.host.clone(),
        online,
        net: net.clone(),
        since: same.map_or(now, |p| p.since),
        observed_at: now,
    })
}

fn where_dir(root: &Path) -> PathBuf {
    root.join("status").join("where")
}

pub fn write_whereabouts(root: &Path, w: &Whereabouts) -> Result<()> {
    let d = where_dir(root);
    let p = d.join(format!("{}.json", normalize_name(&w.user)?));
    std::fs::create_dir_all(&d).map_err(|e| Error::Io { path: d, source: e })?;
    write_atomic(&p, &to_json(w)?)
}

/// 全員分。読めないファイルは飛ばす (居場所は消えても困らない)。
pub fn read_all_whereabouts(root: &Path) -> Result<Vec<Whereabouts>> {
    let d = where_dir(root);
    let rd = match std::fs::read_dir(&d) {
        Ok(rd) => rd,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::Io { path: d, source: e }),
    };
    let mut out: Vec<Whereabouts> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            !name.starts_with('.') && name.ends_with(".json")
        })
        .filter_map(|p| read_json(&p).ok())
        .collect();
    out.sort_by_key(|w| w.user.to_lowercase());
    Ok(out)
}

// ---------------------------------------------------------------------------
// 判定と集計 (純粋な部分)
// ---------------------------------------------------------------------------

/// どの場所にいるか。当てはまらなければ None。
pub fn resolve<'a>(locs: &'a Locations, dir: &Directory, w: &Whereabouts) -> Option<&'a Location> {
    // 申告は何より優先 (家のルータが社内と同じ値でも取り違えない)。在宅は在宅の場所へ、ほかは組み込みの欄 (None)
    match w.net.away {
        Some(Away::Home) => return locs.locations.iter().find(|l| l.home),
        Some(_) => return None,
        None => {}
    }
    let host = w.host.trim().to_lowercase();
    if let Some(l) = dir
        .devices
        .iter()
        .find(|m| m.id == host && !m.location.is_empty())
        .and_then(|m| locs.get(&m.location))
    {
        return Some(l);
    }
    let rules = || {
        locs.locations
            .iter()
            .flat_map(|l| l.rules.iter().map(move |r| (l, r)))
    };
    // VPN: ほかのアダプタ (と、VPN が主になっている場合に備えて主のアダプタ) の IPv4 が範囲にあれば
    let addrs: Vec<Ipv4Addr> = w
        .net
        .other_ipv4
        .iter()
        .chain(w.net.ipv4.iter())
        .filter_map(|a| parse_cidr(a).map(|(ip, _)| ip))
        .collect();
    if let Some((l, _, _)) = rules()
        .filter(|(_, r)| r.kind == RuleKind::Vpn)
        .filter_map(|(l, r)| parse_cidr(&r.value).map(|(net, len)| (l, net, len)))
        .filter(|(_, net, len)| {
            addrs
                .iter()
                .any(|ip| network(*ip, *len) == network(*net, *len))
        })
        .max_by_key(|(_, _, len)| *len)
    {
        return Some(l);
    }
    if let Some(b) = w.net.bssid.as_deref().and_then(normalize_mac)
        && let Some((l, _)) = rules().find(|(_, r)| r.kind == RuleKind::Bssid && r.value == b)
    {
        return Some(l);
    }
    if let Some((ip, _)) = w.net.ipv4.as_deref().and_then(parse_cidr) {
        let best = rules()
            .filter(|(_, r)| r.kind == RuleKind::Subnet)
            .filter_map(|(l, r)| parse_cidr(&r.value).map(|(net, len)| (l, net, len)))
            .filter(|(_, net, len)| network(ip, *len) == network(*net, *len))
            .max_by_key(|(_, _, len)| *len);
        if let Some((l, _, _)) = best {
            return Some(l);
        }
    }
    if let Some(g) = w
        .net
        .gateway
        .as_deref()
        .and_then(|g| normalize_rule(RuleKind::Gateway, g).ok())
        && let Some((l, _)) = rules().find(|(_, r)| r.kind == RuleKind::Gateway && r.value == g)
    {
        return Some(l);
    }
    None
}

/// 場所の画面の 1 人。
#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub user: String,
    /// 名簿の名前。無ければログオン名
    pub name: String,
    pub host: String,
    /// 名簿の個人の連絡先 (PHS・携帯など)。無ければ空
    pub phone: String,
    pub since: NaiveDateTime,
    /// 最終確認 (最後に報告した時刻)
    pub observed_at: NaiveDateTime,
    /// 最終確認から一定時間 (ハートビート 2 回分) たっている (PC が止まっている・スリープかもしれない)
    pub stale: bool,
    /// 「今日の居場所」の申告と、自動で外れる時刻
    pub away: Option<Away>,
    pub away_until: Option<NaiveDateTime>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub location: Location,
    pub people: Vec<Person>,
}

/// 場所ごとの一覧。場所は登録順 (`order`)、人は最終確認が新しい人 → 古い人、その中は名前順。どこにも当たらない人は `unknown`。
/// HatoPo を終了した人 (online = false) は出さない。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Board {
    pub cards: Vec<Card>,
    pub unknown: Vec<Person>,
}

pub fn board(
    locs: &Locations,
    dir: &Directory,
    all: &[Whereabouts],
    now: NaiveDateTime,
    stale_minutes: u64,
) -> Board {
    let mut cards: Vec<Card> = locs
        .locations
        .iter()
        .map(|l| Card {
            location: l.clone(),
            people: Vec::new(),
        })
        .collect();
    let mut unknown = Vec::new();
    let mut builtin: BTreeMap<Away, Vec<Person>> = BTreeMap::new();
    for w in all.iter().filter(|w| w.online) {
        let p = Person {
            user: w.user.clone(),
            name: dir
                .name_of(crate::Kind::User, &w.user)
                .unwrap_or(&w.user)
                .to_string(),
            host: w.host.clone(),
            phone: dir.phone_of(&w.user).to_string(),
            since: w.since,
            observed_at: w.observed_at,
            stale: w.is_stale(now, stale_minutes),
            away: w.net.away,
            away_until: w.net.away_until,
        };
        match resolve(locs, dir, w).and_then(|l| cards.iter_mut().find(|c| c.location.id == l.id)) {
            Some(c) => c.people.push(p),
            None => match w.net.away {
                Some(a) => builtin.entry(a).or_default().push(p),
                None => unknown.push(p),
            },
        }
    }
    // 申告の欄は、管理者が登録した場所の後ろに 在宅 → 外出中 → 会議中 → 休み の順で、居る人がいるときだけ出す
    for (a, people) in builtin {
        cards.push(Card {
            location: Location {
                id: a.builtin_id().into(),
                name: a.label_ja().into(),
                home: a == Away::Home,
                ..Default::default()
            },
            people,
        });
    }
    let order = |a: &Person, b: &Person| (a.stale, &a.name).cmp(&(b.stale, &b.name));
    for c in cards.iter_mut() {
        c.people.sort_by(order);
    }
    unknown.sort_by(order);
    Board { cards, unknown }
}

/// 取り次ぎを頼める相手: その人と同じ登録済みの場所にいて、報告が新しい人 (本人を除く)。
/// 申告の欄 (在宅・外出など) や場所不明の人には頼めないので None。
pub fn nearby<'a>(b: &'a Board, user: &str) -> Option<(&'a Location, Vec<&'a Person>)> {
    let card = b
        .cards
        .iter()
        .filter(|c| Away::from_builtin_id(&c.location.id).is_none() && !c.location.home)
        .find(|c| c.people.iter().any(|p| p.user.eq_ignore_ascii_case(user)))?;
    let near = card
        .people
        .iter()
        .filter(|p| !p.user.eq_ignore_ascii_case(user) && !p.stale)
        .collect();
    Some((&card.location, near))
}

/// どの場所にも当たらなかったネットワークの値と、それが見えた人・PC。
#[derive(Clone, Debug, PartialEq)]
pub struct Unmatched {
    pub kind: RuleKind,
    pub value: String,
    pub ssid: Option<String>,
    /// (ユーザー, PC)
    pub seen: Vec<(String, String)>,
}

/// 未登録のネットワーク。管理画面で「この場所に割り当てる」ために、細かい順 (BSSID → サブネット → ゲートウェイ) に並べる。
pub fn unregistered(locs: &Locations, dir: &Directory, all: &[Whereabouts]) -> Vec<Unmatched> {
    let mut map: BTreeMap<(RuleKind, String), Unmatched> = BTreeMap::new();
    for w in all
        .iter()
        .filter(|w| w.online && w.net.away.is_none() && resolve(locs, dir, w).is_none())
    {
        let cands = [
            (
                RuleKind::Bssid,
                w.net.bssid.as_deref().and_then(normalize_mac),
            ),
            (RuleKind::Subnet, w.net.ipv4.as_deref().and_then(subnet_of)),
            (
                RuleKind::Gateway,
                w.net
                    .gateway
                    .as_deref()
                    .and_then(|g| normalize_rule(RuleKind::Gateway, g).ok()),
            ),
        ];
        for (kind, value) in cands {
            let Some(value) = value else { continue };
            let e = map
                .entry((kind, value.clone()))
                .or_insert_with(|| Unmatched {
                    kind,
                    value,
                    ssid: None,
                    seen: Vec::new(),
                });
            if kind == RuleKind::Bssid && e.ssid.is_none() {
                e.ssid = w.net.ssid.clone();
            }
            e.seen.push((w.user.clone(), w.host.clone()));
        }
    }
    map.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Member;
    use chrono::NaiveDate;

    fn at(d: u32, h: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 12, d)
            .unwrap()
            .and_hms_opt(h, 0, 0)
            .unwrap()
    }

    fn admin() -> Origin {
        Origin {
            user: "admin".into(),
            host: "PC-0001".into(),
        }
    }

    fn rule(kind: RuleKind, v: &str) -> Rule {
        Rule {
            kind,
            value: v.into(),
        }
    }

    fn loc(id: &str, name: &str, order: i32, rules: Vec<Rule>) -> Location {
        Location {
            id: id.into(),
            name: name.into(),
            order,
            extensions: vec![Extension {
                number: "123".into(),
                label: String::new(),
            }],
            rules,
            ..Default::default()
        }
    }

    fn sample() -> Locations {
        let mut l = Locations {
            locations: vec![
                loc(
                    "loc-1",
                    "本館 1F",
                    1,
                    vec![rule(RuleKind::Gateway, "192.168.1.1")],
                ),
                loc(
                    "loc-2",
                    "本館 2F",
                    2,
                    vec![rule(RuleKind::Subnet, "192.168.0.0/16")],
                ),
                loc(
                    "loc-3",
                    "本館 2F 加工場",
                    3,
                    vec![
                        rule(RuleKind::Subnet, "192.168.12.0/24"),
                        rule(RuleKind::Bssid, "AA-BB-CC-DD-EE-01"),
                    ],
                ),
            ],
            ..Default::default()
        };
        l.normalize().unwrap();
        l
    }

    fn w(user: &str, host: &str, net: Observation, observed: NaiveDateTime) -> Whereabouts {
        Whereabouts {
            user: user.into(),
            host: host.into(),
            online: true,
            net,
            since: observed,
            observed_at: observed,
        }
    }

    fn net(gw: Option<&str>, ip: Option<&str>, bssid: Option<&str>) -> Observation {
        Observation {
            gateway: gw.map(Into::into),
            ipv4: ip.map(Into::into),
            bssid: bssid.map(Into::into),
            ssid: None,
            ..Default::default()
        }
    }

    #[test]
    fn declared_home_beats_network_and_goes_to_home_card() {
        let mut l = sample();
        let dir = Directory::default();
        let now = atm(12, 9, 20);
        // 家のルータが社内 (本館 1F) と同じ値でも、在宅の申告が勝つ
        let mut h = w(
            "hanako",
            "pc-9",
            net(Some("192.168.1.1"), None, None),
            at(12, 9),
        );
        h.net.away = Some(Away::Home);
        assert_eq!(resolve(&l, &dir, &h), None, "在宅の場所が未指定なら None");
        let b = board(&l, &dir, std::slice::from_ref(&h), now, 30);
        assert!(
            b.cards
                .iter()
                .filter(|c| !c.location.home)
                .all(|c| c.people.is_empty())
        );
        let last = b.cards.last().unwrap();
        assert_eq!(
            (
                last.location.name.as_str(),
                last.location.home,
                last.people.len()
            ),
            ("在宅", true, 1),
            "未指定でも組み込みの「在宅」の欄に出す"
        );
        assert!(b.unknown.is_empty());
        assert!(
            unregistered(&l, &dir, std::slice::from_ref(&h)).is_empty(),
            "家のネットワークは未登録に出さない"
        );
        assert!(
            board(&l, &dir, &[], now, 30)
                .cards
                .iter()
                .all(|c| !c.location.home),
            "誰も在宅でなければ組み込みの欄は出さない"
        );
        // 管理者が在宅の場所を指定していればそこへ (メモ・内線を付けられる)
        l.locations[1].home = true;
        assert_eq!(resolve(&l, &dir, &h).map(|x| x.id.as_str()), Some("loc-2"));
        let b = board(&l, &dir, std::slice::from_ref(&h), now, 30);
        let homes: Vec<_> = b.cards.iter().filter(|c| c.location.home).collect();
        assert_eq!((homes.len(), homes[0].people.len()), (1, 1));
        // 在宅の場所は 1 つだけ
        l.locations[0].home = true;
        assert!(l.normalize().is_err());
    }

    #[test]
    fn home_flag_changes_trigger_a_write_and_old_files_read_as_not_home() {
        let me = Origin {
            user: "taro".into(),
            host: "pc-1".into(),
        };
        let a = net(Some("192.168.1.1"), None, None);
        let first = next_whereabouts(None, &me, &a, true, at(12, 9), 15).unwrap();
        let mut h = a.clone();
        h.away = Some(Away::Home);
        h.away_until = Some(at(13, 0));
        let w = next_whereabouts(Some(&first), &me, &h, true, atm(12, 9, 1), 15)
            .expect("在宅に切り替えたらすぐ書く");
        assert_eq!(w.since, atm(12, 9, 1));
        let json = serde_json::to_string(&first).unwrap();
        assert!(!json.contains("away"), "申告が無ければ書かない: {json}");
        let old: Whereabouts = serde_json::from_str(&json).unwrap();
        assert_eq!(old.net.away, None);
        let json = serde_json::to_string(&w).unwrap();
        assert!(json.contains(r#""away":"home""#), "{json}");
    }

    #[test]
    fn out_meeting_off_go_to_their_own_cards_in_fixed_order_with_until() {
        let l = sample();
        let dir = Directory::default();
        let now = atm(12, 9, 20);
        let decl = |user: &str, a: Away, until: NaiveDateTime| {
            let mut x = w(
                user,
                "pc-9",
                net(Some("192.168.1.1"), None, None),
                at(12, 9),
            );
            x.net.away = Some(a);
            x.net.away_until = Some(until);
            x
        };
        let all = [
            decl("d-off", Away::Off, at(13, 0)),
            decl("c-meet", Away::Meeting, atm(12, 10, 0)),
            decl("b-out", Away::Out, atm(12, 11, 0)),
            decl("a-home", Away::Home, at(13, 0)),
        ];
        let b = board(&l, &dir, &all, now, 30);
        let tail: Vec<(&str, &str, &str)> = b.cards[l.locations.len()..]
            .iter()
            .map(|c| {
                (
                    c.location.id.as_str(),
                    c.location.name.as_str(),
                    c.people[0].user.as_str(),
                )
            })
            .collect();
        assert_eq!(
            tail,
            [
                ("home", "在宅", "a-home"),
                ("out", "外出中", "b-out"),
                ("meeting", "会議中", "c-meet"),
                ("off", "休み", "d-off"),
            ]
        );
        assert_eq!(
            b.cards[l.locations.len() + 2].people[0].away_until,
            Some(atm(12, 10, 0))
        );
        assert!(
            b.cards[..l.locations.len()]
                .iter()
                .all(|c| c.people.is_empty())
        );
        assert!(unregistered(&l, &dir, &all).is_empty());
        for a in Away::ALL {
            assert_eq!(Away::from_builtin_id(a.builtin_id()), Some(a));
        }
        assert_eq!(Away::from_builtin_id("loc-1"), None);
    }

    #[test]
    fn nearby_lists_fresh_colleagues_in_same_registered_location() {
        let l = sample();
        let dir = Directory::default();
        let gw = || net(Some("192.168.1.1"), None, None);
        let mut home = w("e-home", "pc-5", gw(), atm(12, 9, 10));
        home.net.away = Some(Away::Home);
        let all = [
            w("Taro", "pc-1", gw(), atm(12, 9, 10)),
            w("b-near", "pc-2", gw(), atm(12, 9, 10)),
            w("c-stale", "pc-3", gw(), atm(12, 8, 0)),
            w(
                "d-other",
                "pc-4",
                net(None, Some("192.168.12.5/24"), None),
                atm(12, 9, 10),
            ),
            home,
        ];
        let b = board(&l, &dir, &all, atm(12, 9, 20), 30);
        let (loc, near) = nearby(&b, "taro").unwrap();
        assert_eq!(loc.id, "loc-1");
        let names: Vec<&str> = near.iter().map(|p| p.user.as_str()).collect();
        assert_eq!(names, ["b-near"], "本人・古い報告の人・別の場所の人は除く");
        assert_eq!(nearby(&b, "e-home"), None, "申告の欄の人には頼めない");
        assert_eq!(nearby(&b, "nobody"), None);
    }

    #[test]
    fn person_carries_phone_from_directory() {
        let l = sample();
        let dir = Directory {
            users: vec![crate::Member {
                id: "taro".into(),
                name: "山田 太郎".into(),
                phone: "PHS 4321".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let all = [w(
            "Taro",
            "pc-1",
            net(Some("192.168.1.1"), None, None),
            at(12, 9),
        )];
        let b = board(&l, &dir, &all, atm(12, 9, 5), 30);
        assert_eq!(b.cards[0].people[0].phone, "PHS 4321");
    }

    #[test]
    fn missing_file_is_empty_and_save_round_trips() {
        let d = tempfile::tempdir().unwrap();
        let empty = Locations::load(d.path()).unwrap();
        assert_eq!(empty.revision, 0);
        let saved = sample().save(d.path(), &admin(), at(12, 9)).unwrap();
        assert_eq!(saved.revision, 1);
        assert_eq!(Locations::load(d.path()).unwrap(), saved);
    }

    #[test]
    fn concurrent_admins_are_detected() {
        let d = tempfile::tempdir().unwrap();
        let a = Locations::load(d.path()).unwrap();
        let b = a.clone();
        a.save(d.path(), &admin(), at(12, 9)).unwrap();
        assert!(matches!(
            b.save(d.path(), &admin(), at(12, 9)),
            Err(Error::Conflict { .. })
        ));
    }

    #[test]
    fn broken_file_is_an_error_not_empty() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(LOCATIONS_FILE), "{").unwrap();
        assert!(Locations::load(d.path()).is_err());
    }

    #[test]
    fn normalize_sorts_and_cleans_values() {
        let l = sample();
        let names: Vec<&str> = l.locations.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["本館 1F", "本館 2F", "本館 2F 加工場"]);
        assert_eq!(l.locations[2].rules[1].value, "aa:bb:cc:dd:ee:01");
    }

    #[test]
    fn bad_values_are_rejected() {
        let bads = [
            loc("loc-1", "", 0, vec![]),
            loc("loc-1", "a", 0, vec![rule(RuleKind::Gateway, "192.168.1")]),
            loc(
                "loc-1",
                "a",
                0,
                vec![rule(RuleKind::Subnet, "192.168.1.0/33")],
            ),
            loc("loc-1", "a", 0, vec![rule(RuleKind::Subnet, "192.168.1.0")]),
            loc("loc-1", "a", 0, vec![rule(RuleKind::Bssid, "aa:bb:cc")]),
            loc("a/b", "a", 0, vec![]),
        ];
        for bad in bads {
            let mut l = Locations {
                locations: vec![bad.clone()],
                ..Default::default()
            };
            assert!(l.normalize().is_err(), "{bad:?}");
        }
        let mut dup = Locations {
            locations: vec![loc("x", "a", 0, vec![]), loc("X", "b", 0, vec![])],
            ..Default::default()
        };
        assert!(dup.normalize().is_err(), "ID の重複");
        let mut same_rule = Locations {
            locations: vec![
                loc("x", "a", 0, vec![rule(RuleKind::Bssid, "aabbccddeeff")]),
                loc(
                    "y",
                    "b",
                    0,
                    vec![rule(RuleKind::Bssid, "AA:BB:CC:DD:EE:FF")],
                ),
            ],
            ..Default::default()
        };
        let e = same_rule.normalize().unwrap_err().to_string();
        assert!(e.contains("両方"), "{e}");
    }

    #[test]
    fn subnet_rule_is_stored_as_network_address() {
        assert_eq!(
            normalize_rule(RuleKind::Subnet, " 192.168.12.34/24 ").unwrap(),
            "192.168.12.0/24"
        );
        assert_eq!(subnet_of("10.1.2.3/8").unwrap(), "10.0.0.0/8");
        assert_eq!(subnet_of("10.1.2.3/0").unwrap(), "0.0.0.0/0");
    }

    #[test]
    fn mac_forms_are_normalized() {
        for s in [
            "AA-BB-CC-DD-EE-FF",
            "aabb.ccdd.eeff",
            "aabbccddeeff",
            "aa:bb:cc:dd:ee:ff",
        ] {
            assert_eq!(normalize_mac(s).unwrap(), "aa:bb:cc:dd:ee:ff", "{s}");
        }
        assert_eq!(normalize_mac("gg:bb:cc:dd:ee:ff"), None);
    }

    #[test]
    fn empty_extension_rows_are_dropped() {
        let mut l = Locations {
            locations: vec![Location {
                id: "x".into(),
                name: "a".into(),
                extensions: vec![
                    Extension {
                        number: " 123 ".into(),
                        label: "入口".into(),
                    },
                    Extension::default(),
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        l.normalize().unwrap();
        assert_eq!(l.locations[0].extensions.len(), 1);
        assert_eq!(l.locations[0].extensions[0].number, "123");
    }

    #[test]
    fn resolve_priority_fixed_then_bssid_then_longest_subnet_then_gateway() {
        let l = sample();
        let mut dir = Directory::default();
        let t = at(12, 9);
        let id = |o: Option<&Location>| o.map(|l| l.id.clone());

        // ゲートウェイだけ
        let gw = w("taro", "pc-1", net(Some("192.168.1.1"), None, None), t);
        assert_eq!(id(resolve(&l, &dir, &gw)), Some("loc-1".into()));
        // サブネットはゲートウェイより先。/24 が /16 より先
        let sub = w(
            "taro",
            "pc-1",
            net(Some("192.168.1.1"), Some("192.168.12.34/24"), None),
            t,
        );
        assert_eq!(id(resolve(&l, &dir, &sub)), Some("loc-3".into()));
        let wide = w("taro", "pc-1", net(None, Some("192.168.50.2/24"), None), t);
        assert_eq!(id(resolve(&l, &dir, &wide)), Some("loc-2".into()));
        // BSSID は大文字・区切りが違っても当たり、サブネットより先
        let wifi = w(
            "taro",
            "pc-1",
            net(
                Some("192.168.1.1"),
                Some("192.168.50.2/24"),
                Some("aa:bb:cc:dd:ee:01"),
            ),
            t,
        );
        assert_eq!(id(resolve(&l, &dir, &wifi)), Some("loc-3".into()));
        // 端末に固定した場所が一番先 (名簿は小文字、報告は大文字でもよい)
        dir.devices.push(Member {
            id: "pc-1".into(),
            location: "loc-1".into(),
            ..Default::default()
        });
        let fixed = w("taro", "PC-1", wifi.net.clone(), t);
        assert_eq!(id(resolve(&l, &dir, &fixed)), Some("loc-1".into()));
        // 当たらない
        let none = w(
            "taro",
            "pc-9",
            net(Some("10.0.0.1"), Some("10.0.0.5/24"), None),
            t,
        );
        assert_eq!(resolve(&l, &dir, &none), None);
    }

    #[test]
    fn fixed_location_that_no_longer_exists_falls_back_to_network() {
        let l = sample();
        let mut dir = Directory::default();
        dir.devices.push(Member {
            id: "pc-1".into(),
            location: "loc-99".into(),
            ..Default::default()
        });
        let gw = w(
            "taro",
            "pc-1",
            net(Some("192.168.1.1"), None, None),
            at(12, 9),
        );
        assert_eq!(resolve(&l, &dir, &gw).map(|l| l.id.as_str()), Some("loc-1"));
    }

    fn atm(d: u32, h: u32, m: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 12, d)
            .unwrap()
            .and_hms_opt(h, m, 0)
            .unwrap()
    }

    #[test]
    fn next_whereabouts_writes_on_change_or_every_heartbeat() {
        let me = Origin {
            user: "taro".into(),
            host: "pc-1".into(),
        };
        let a = net(Some("192.168.1.1"), None, None);
        let first = next_whereabouts(None, &me, &a, true, at(12, 9), 15).expect("初回は書く");
        assert_eq!(first.since, at(12, 9));
        // 15 分たつまでは書かない
        assert_eq!(
            next_whereabouts(Some(&first), &me, &a, true, atm(12, 9, 14), 15),
            None
        );
        // 15 分たったら最終確認だけ改め、since は保つ
        let beat = next_whereabouts(Some(&first), &me, &a, true, atm(12, 9, 15), 15).unwrap();
        assert_eq!(
            next_whereabouts(Some(&first), &me, &a, true, atm(12, 9, 15), 30),
            None,
            "間隔を 30 分にすると 15 分では書かない"
        );
        assert_eq!((beat.since, beat.observed_at), (at(12, 9), atm(12, 9, 15)));
        // 日をまたいでも同じ
        let next_day = next_whereabouts(Some(&first), &me, &a, true, at(13, 8), 15).unwrap();
        assert_eq!(
            (next_day.since, next_day.observed_at),
            (at(12, 9), at(13, 8))
        );
        // 時計が戻った (最終確認が未来) ら書き直す
        assert!(next_whereabouts(Some(&first), &me, &a, true, atm(12, 8, 59), 15).is_some());
        // 値が変わったら書き、since を改める
        let b = net(Some("192.168.2.1"), None, None);
        let moved = next_whereabouts(Some(&first), &me, &b, true, at(12, 11), 15).unwrap();
        assert_eq!(moved.since, at(12, 11));
        // 終了
        let off = next_whereabouts(Some(&first), &me, &a, false, at(12, 17), 15).unwrap();
        assert!(!off.online);
        // 別の PC に移った
        let other = Origin {
            user: "taro".into(),
            host: "pc-2".into(),
        };
        assert!(next_whereabouts(Some(&first), &other, &a, true, at(12, 11), 15).is_some());
    }

    #[test]
    fn whereabouts_round_trip_and_garbage_is_ignored() {
        let d = tempfile::tempdir().unwrap();
        let a = w(
            "Taro",
            "PC-1",
            net(Some("192.168.1.1"), Some("192.168.1.5/24"), None),
            at(12, 9),
        );
        write_whereabouts(d.path(), &a).unwrap();
        write_whereabouts(
            d.path(),
            &w("jiro", "pc-2", Observation::default(), at(12, 9)),
        )
        .unwrap();
        std::fs::write(d.path().join("status/where/bad.json"), "{").unwrap();
        assert!(
            d.path().join("status/where/taro.json").exists(),
            "ファイル名は小文字"
        );
        let all = read_all_whereabouts(d.path()).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].user, "jiro");
        assert_eq!(all[1], a);
    }

    #[test]
    fn no_where_folder_is_empty() {
        let d = tempfile::tempdir().unwrap();
        assert!(read_all_whereabouts(d.path()).unwrap().is_empty());
    }

    #[test]
    fn board_groups_people_and_hides_offline() {
        let l = sample();
        let mut dir = Directory::default();
        dir.users.push(Member {
            id: "taro".into(),
            name: "山田 太郎".into(),
            ..Default::default()
        });
        let now = atm(12, 9, 20);
        let mut off = w(
            "saburo",
            "pc-3",
            net(Some("192.168.1.1"), None, None),
            at(12, 9),
        );
        off.online = false;
        let all = [
            w(
                "taro",
                "pc-1",
                net(Some("192.168.1.1"), None, None),
                at(12, 9),
            ),
            w("jiro", "pc-2", net(Some("10.0.0.1"), None, None), at(11, 9)),
            off,
        ];
        let b = board(&l, &dir, &all, now, 30);
        assert_eq!(b.cards.len(), 3, "人がいない場所も出す (内線を見るため)");
        assert_eq!(b.cards[0].people.len(), 1);
        assert_eq!(b.cards[0].people[0].name, "山田 太郎");
        assert_eq!(b.cards[0].people[0].observed_at, at(12, 9));
        assert!(!b.cards[0].people[0].stale, "20 分前の報告はまだ新しい");
        assert_eq!(b.unknown.len(), 1);
        assert_eq!(b.unknown[0].name, "jiro");
        assert!(b.unknown[0].stale, "前日の報告は古い印");
    }

    #[test]
    fn stale_after_30_minutes_and_listed_last() {
        let l = sample();
        let dir = Directory::default();
        let gw = || net(Some("192.168.1.1"), None, None);
        let all = [
            w("a-old", "pc-1", gw(), atm(12, 9, 0)),
            w("b-new", "pc-2", gw(), atm(12, 9, 25)),
        ];
        assert!(!all[0].is_stale(atm(12, 9, 29), 30));
        assert!(all[0].is_stale(atm(12, 9, 30), 30));
        assert!(
            !all[0].is_stale(atm(12, 9, 30), 60),
            "間隔を長くすると灰色になるのも遅い"
        );
        let b = board(&l, &dir, &all, atm(12, 9, 40), 30);
        let names: Vec<(&str, bool)> = b.cards[0]
            .people
            .iter()
            .map(|p| (p.name.as_str(), p.stale))
            .collect();
        assert_eq!(names, [("b-new", false), ("a-old", true)], "古い人は後ろ");
    }

    #[test]
    fn unregistered_lists_candidates_finest_first() {
        let l = sample();
        let dir = Directory::default();
        let mut wifi = net(
            Some("10.0.0.1"),
            Some("10.0.0.5/24"),
            Some("AA-BB-CC-00-00-01"),
        );
        wifi.ssid = Some("office".into());
        let all = [
            w("taro", "pc-1", wifi, at(12, 9)),
            w(
                "jiro",
                "pc-2",
                net(Some("10.0.0.1"), Some("10.0.0.6/24"), None),
                at(12, 9),
            ),
            w(
                "saburo",
                "pc-3",
                net(Some("192.168.1.1"), None, None),
                at(12, 9),
            ),
        ];
        let u = unregistered(&l, &dir, &all);
        let keys: Vec<(RuleKind, &str, usize)> = u
            .iter()
            .map(|m| (m.kind, m.value.as_str(), m.seen.len()))
            .collect();
        assert_eq!(
            keys,
            [
                (RuleKind::Bssid, "aa:bb:cc:00:00:01", 1),
                (RuleKind::Subnet, "10.0.0.0/24", 2),
                (RuleKind::Gateway, "10.0.0.1", 2),
            ],
            "判定済みの人 (saburo) は出さない"
        );
        assert_eq!(u[0].ssid.as_deref(), Some("office"));
    }

    /// v0.10.0 Ken 依頼: VPN (Tailscale など) をつないでいれば在宅と判定する
    #[test]
    fn vpn_address_in_range_resolves_before_wifi_and_router() {
        let mut l = sample();
        l.locations.push(Location {
            home: true,
            ..loc(
                "loc-9",
                "在宅",
                9,
                vec![rule(RuleKind::Vpn, " 100.68.44.30/10 ")],
            )
        });
        l.normalize().unwrap();
        assert_eq!(
            l.get("loc-9").unwrap().rules[0].value,
            "100.64.0.0/10",
            "範囲にそろえる"
        );
        let dir = Directory::default();
        let t = NaiveDate::from_ymd_opt(2026, 12, 12)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap();
        // 家のルータが社内の範囲 (192.168.12.0/24) と同じでも、VPN があれば在宅
        let home = Observation {
            gateway: Some("192.168.12.1".into()),
            ipv4: Some("192.168.12.34/24".into()),
            bssid: Some("aa:bb:cc:dd:ee:01".into()),
            other_ipv4: vec!["100.68.44.30/32".into()],
            ..Default::default()
        };
        let got = resolve(&l, &dir, &w("taro", "pc-1", home.clone(), t));
        assert_eq!(got.map(|x| x.id.as_str()), Some("loc-9"));
        // VPN が切れれば社内の判定に戻る
        let office = Observation {
            other_ipv4: vec![],
            ..home.clone()
        };
        let got = resolve(&l, &dir, &w("taro", "pc-1", office, t));
        assert_eq!(got.map(|x| x.id.as_str()), Some("loc-3"));
        // 範囲の外の VPN (別のアドレス) は当てはまらない
        let other = Observation {
            other_ipv4: vec!["10.8.0.2/24".into()],
            ..home.clone()
        };
        let got = resolve(&l, &dir, &w("taro", "pc-1", other, t));
        assert_eq!(got.map(|x| x.id.as_str()), Some("loc-3"));
        // VPN が主のアダプタになっている (全部のトンネル) 場合も当てはまる
        let full = Observation {
            gateway: Some("100.64.0.1".into()),
            ipv4: Some("100.70.1.2/32".into()),
            ..Default::default()
        };
        let got = resolve(&l, &dir, &w("taro", "pc-1", full, t));
        assert_eq!(got.map(|x| x.id.as_str()), Some("loc-9"));
        // 書き方の誤りは拒む
        assert!(normalize_rule(RuleKind::Vpn, "100.64.0.0").is_err());
    }

    #[test]
    fn old_whereabouts_without_other_ipv4_still_load() {
        let w: Whereabouts = serde_json::from_str(
            r#"{"user":"taro","host":"pc-1","online":true,"gateway":"192.168.1.1","since":"2026-12-12T09:00:00","observed_at":"2026-12-12T09:00:00"}"#,
        )
        .unwrap();
        assert!(w.net.other_ipv4.is_empty());
        let text = serde_json::to_string(&w).unwrap();
        assert!(!text.contains("other_ipv4"), "空なら書かない");
    }

    #[test]
    fn vpn_range_is_suggested_from_adapter_address() {
        assert_eq!(
            suggest_vpn_range("100.68.44.30/32").as_deref(),
            Some("100.64.0.0/10")
        );
        assert_eq!(
            suggest_vpn_range("10.8.0.6/32").as_deref(),
            Some("10.8.0.0/24")
        );
        assert_eq!(
            suggest_vpn_range("10.20.3.5/16").as_deref(),
            Some("10.20.0.0/16")
        );
        assert_eq!(
            suggest_vpn_range("10.1.2.3/8").as_deref(),
            Some("10.1.0.0/16"),
            "広すぎる範囲は狭める"
        );
        assert_eq!(suggest_vpn_range("x"), None);
    }

    #[test]
    fn home_vpn_rule_goes_to_home_location_or_creates_one() {
        let mut l = sample();
        assert_eq!(l.add_home_vpn_rule("100.64.0.0/10"), "在宅");
        assert_eq!(
            l.add_home_vpn_rule("100.64.0.0/10"),
            "在宅",
            "2 回押しても 1 件"
        );
        let home: Vec<_> = l.locations.iter().filter(|x| x.home).collect();
        assert_eq!(home.len(), 1);
        assert_eq!(home[0].id, "loc-4");
        assert_eq!(home[0].order, 4);
        assert_eq!(home[0].rules, vec![rule(RuleKind::Vpn, "100.64.0.0/10")]);
        l.normalize().unwrap();

        // 在宅の場所が既にあればそこへ足す
        let mut l = sample();
        l.locations[0].home = true;
        assert_eq!(l.add_home_vpn_rule("10.8.0.0/24"), "本館 1F");
        assert_eq!(l.locations.len(), 3);
    }

    /// 自動の安全確認の指摘 (2026-12): 広すぎる VPN の範囲で全員が在宅になる
    #[test]
    fn vpn_rule_rejects_too_wide_ranges_and_overlap_with_office_subnets() {
        assert!(normalize_rule(RuleKind::Vpn, "0.0.0.0/0").is_err());
        assert!(normalize_rule(RuleKind::Vpn, "10.0.0.0/7").is_err());
        assert!(normalize_rule(RuleKind::Vpn, "10.0.0.0/8").is_ok());

        let with_vpn = |range: &str| {
            let mut l = sample();
            l.locations.push(Location {
                home: true,
                ..loc("loc-9", "在宅", 9, vec![rule(RuleKind::Vpn, range)])
            });
            l.normalize()
        };
        // sample の「本館 2F」は 192.168.0.0/16
        let err = with_vpn("192.168.200.0/24").unwrap_err().to_string();
        assert!(err.contains("重なっています"), "{err}");
        assert!(with_vpn("192.0.0.0/8").is_err(), "広い側から重なっても拒む");
        assert!(with_vpn("100.64.0.0/10").is_ok());
    }
}

//! 名簿 (`directory.json`)。通知先にするユーザーと端末の一覧。管理画面だけが書く。
//!
//! 名簿は管理者が宛先を選ぶためと、最終アクセスなどを一覧にするためのもの。
//! 利用者の HatoPo は差出人の名前を出すために読むだけ (名簿に無い人・PC にも通知は届く)。

use crate::loft::{Lock, read_json, to_json, write_atomic};
use crate::model::normalize_name;
use crate::{Error, Kind, Origin, Result};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};

pub const DIRECTORY_FILE: &str = "directory.json";

/// CSV の 1 列目がこれに一致したら、1 行目を見出しとして読み飛ばす。
const HEADER_WORDS: &[&str] = &[
    "ログオン名",
    "ユーザー名",
    "ユーザー",
    "ログイン名",
    "コンピューター名",
    "コンピュータ名",
    "端末名",
    "pc名",
    "id",
];

/// 名簿の 1 行。`id` はログオン名かコンピューター名 (小文字に正規化して持つ)。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Member {
    pub id: String,
    /// 氏名や設置場所など、人が見て分かる名前
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub note: String,
    /// 端末 (据え置きの PC) に固定した場所の ID (`locations.json`)。空なら固定しない。ユーザーでは使わない
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub location: String,
    /// 個人の連絡先 (PHS・携帯など。［場所と内線］で名前の横に出す)。空なら無し。端末では使わない
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub phone: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Directory {
    /// 保存のたびに 1 増える。管理者 2 人が同時に直したときの検出に使う
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub users: Vec<Member>,
    #[serde(default)]
    pub devices: Vec<Member>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<NaiveDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<Origin>,
}

fn path(root: &Path) -> PathBuf {
    root.join(DIRECTORY_FILE)
}

impl Directory {
    /// 無ければ空の名簿 (版 0)。壊れていれば `Broken` (黙って空にすると、保存した瞬間に名簿が消える)。
    pub fn load(root: &Path) -> Result<Directory> {
        let p = path(root);
        if !p.exists() {
            return Ok(Directory::default());
        }
        read_json(&p)
    }

    /// 保存する。読んだときから他の人が保存していたら `Conflict`。成功したら保存後の名簿を返す。
    pub fn save(&self, root: &Path, by: &Origin, now: NaiveDateTime) -> Result<Directory> {
        let mut next = self.clone();
        next.normalize()?;
        let p = path(root);
        let _lock = Lock::acquire(&p, "directory")?;
        let current = Directory::load(root)?;
        if current.revision != self.revision {
            return Err(Error::Conflict {
                id: DIRECTORY_FILE.into(),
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

    /// 名簿に載っている名前。載っていない・名前が空なら `None`。ID の大文字小文字は問わない。
    pub fn name_of(&self, kind: Kind, id: &str) -> Option<&str> {
        let list = match kind {
            Kind::User => &self.users,
            Kind::Device => &self.devices,
            Kind::Broadcast => return None,
        };
        let id = id.trim().to_lowercase();
        list.iter()
            .find(|m| m.id == id)
            .map(|m| m.name.as_str())
            .filter(|n| !n.is_empty())
    }

    /// ユーザーの個人の連絡先 (PHS・携帯)。無ければ空。
    pub fn phone_of(&self, user: &str) -> &str {
        let id = user.trim().to_lowercase();
        self.users
            .iter()
            .find(|m| m.id == id)
            .map(|m| m.phone.as_str())
            .unwrap_or("")
    }

    /// ID を小文字にそろえ、空・パスを壊す文字・重複を弾く。並びは ID 順にする。
    pub fn normalize(&mut self) -> Result<()> {
        for (label, list) in [("ユーザー", &mut self.users), ("端末", &mut self.devices)] {
            let mut seen = HashSet::new();
            for m in list.iter_mut() {
                m.id = normalize_name(&m.id)?;
                m.name = m.name.trim().to_string();
                m.note = m.note.trim().to_string();
                m.location = m.location.trim().to_lowercase();
                m.phone = m.phone.trim().to_string();
                if !seen.insert(m.id.clone()) {
                    return Err(Error::Invalid(format!(
                        "{label}「{}」が名簿に 2 回あります。",
                        m.id
                    )));
                }
            }
            list.sort_by(|a, b| a.id.cmp(&b.id));
        }
        Ok(())
    }
}

/// 名簿を一括登録するために CSV で渡された 1 行が読めなかった理由。
#[derive(Clone, Debug, PartialEq)]
pub struct ImportError {
    /// 1 始まりの物理行番号 (見出し行も数える)。
    pub line: usize,
    pub raw: String,
    pub detail: String,
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}行目「{}」: {}", self.line, self.raw, self.detail)
    }
}

/// CSV からの名簿一括取り込みの結果。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImportResult {
    pub members: Vec<Member>,
    pub errors: Vec<ImportError>,
    /// 4 列目 (ユーザーは連絡先、端末は場所) がある CSV か。無ければ取り込みで既存の値を保つ
    pub has_fourth_column: bool,
    /// `members` の各行の CSV 上の行番号 (`members` と同じ並び)
    pub lines: Vec<usize>,
}

impl ImportResult {
    /// 端末の 4 列目 (場所の名前か ID) を `find` で場所の ID に直す。空は固定なし。
    /// 見つからない行は取り込まずエラーに移す。
    pub fn resolve_places(&mut self, find: impl Fn(&str) -> Option<String>) {
        let members = std::mem::take(&mut self.members);
        let lines = std::mem::take(&mut self.lines);
        for (mut m, line) in members.into_iter().zip(lines) {
            if !m.location.is_empty() {
                match find(&m.location) {
                    Some(id) => m.location = id,
                    None => {
                        self.errors.push(ImportError {
                            line,
                            raw: format!("{},{},{},{}", m.id, m.name, m.note, m.location),
                            detail: format!("場所「{}」は登録されていません", m.location),
                        });
                        continue;
                    }
                }
            }
            self.members.push(m);
            self.lines.push(line);
        }
        self.errors.sort_by_key(|e| e.line);
    }
}

/// UTF-8 (BOM 可) / Shift-JIS (CP932) を自動判定してテキストに戻す。
pub fn decode_csv_bytes(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(b"\xEF\xBB\xBF") {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    encoding_rs::SHIFT_JIS.decode(bytes).0.into_owned()
}

/// CSV (`ログオン名,名前,メモ[,4 列目]` 列順) を読む。見出し行は自動で読み飛ばし、
/// 1 行ごとに ID を検査する。不正な行は取り込まずエラーに積み、有効な行だけ返す。
/// 4 列目はユーザーなら連絡先 (`phone`)、端末なら場所 (`location`。名前か ID のまま入れ、管理画面が ID に直す)。
pub fn import_members_csv(bytes: &[u8], kind: Kind) -> ImportResult {
    let text = decode_csv_bytes(bytes);
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());

    let mut result = ImportResult::default();
    for (i, rec) in rdr.records().enumerate() {
        let line = i + 1;
        let rec = match rec {
            Ok(rec) => rec,
            Err(e) => {
                result.errors.push(ImportError {
                    line,
                    raw: String::new(),
                    detail: format!("CSV として読めません: {e}"),
                });
                continue;
            }
        };
        if rec.len() >= 4 {
            result.has_fourth_column = true;
        }
        if i == 0 && is_header_row(&rec) {
            continue;
        }
        let field = |n: usize| unquote_excel(rec.get(n).unwrap_or("").trim()).trim();
        let id_raw = field(0);
        let name = field(1).to_string();
        let note = field(2).to_string();
        let fourth = field(3).to_string();
        if id_raw.is_empty() && name.is_empty() && note.is_empty() && fourth.is_empty() {
            continue;
        }
        match normalize_name(id_raw) {
            Ok(id) => {
                let mut m = Member {
                    id,
                    name,
                    note,
                    ..Default::default()
                };
                if kind == Kind::Device {
                    m.location = fourth;
                } else {
                    m.phone = fourth;
                }
                result.members.push(m);
                result.lines.push(line);
            }
            Err(e) => result.errors.push(ImportError {
                line,
                raw: rec.iter().collect::<Vec<_>>().join(","),
                detail: e.to_string(),
            }),
        }
    }
    result
}

/// 名簿を CSV に書き出す (取り込みと同じ列順で、そのまま直して取り込み直せる)。
/// Excel で化けないよう UTF-8 の BOM 付き・CRLF。4 列目は、ユーザーは連絡先、端末は場所
/// (`place_name` で場所の ID を人の読める名前に直す)。
pub fn export_members_csv(
    list: &[Member],
    kind: Kind,
    place_name: impl Fn(&str) -> String,
) -> Vec<u8> {
    let header: [&str; 4] = if kind == Kind::Device {
        ["コンピューター名", "名前", "メモ", "場所"]
    } else {
        ["ログオン名", "名前", "メモ", "連絡先"]
    };
    let mut w = csv::WriterBuilder::new()
        .terminator(csv::Terminator::CRLF)
        .from_writer(b"\xEF\xBB\xBF".to_vec());
    // Vec への書き込みは失敗しない
    let _ = w.write_record(header);
    for m in list {
        let fourth = if kind == Kind::Device {
            if m.location.is_empty() {
                String::new()
            } else {
                place_name(&m.location)
            }
        } else {
            m.phone.clone()
        };
        let _ = w.write_record([
            excel_safe(&m.id),
            excel_safe(&m.name),
            excel_safe(&m.note),
            excel_safe(&fourth),
        ]);
    }
    w.into_inner().unwrap_or_default()
}

/// Excel が数式として読む先頭の文字。
const FORMULA_START: &[char] = &['=', '+', '-', '@', '\t', '\r'];

/// 書き出す値が数式として動かないよう、数式に見える値の頭に `'` を付ける (CSV 注入の対策)。
/// 取り込みでは `unquote_excel` で外すので、往復しても値は変わらない。
fn excel_safe(v: &str) -> String {
    if v.starts_with(FORMULA_START) {
        format!("'{v}")
    } else {
        v.to_string()
    }
}

/// `excel_safe` が付けた `'` を外す (`'` の次が数式の頭の文字のときだけ)。
fn unquote_excel(v: &str) -> &str {
    match v.strip_prefix('\'') {
        Some(rest) if rest.starts_with(FORMULA_START) => rest,
        _ => v,
    }
}

fn is_header_row(rec: &csv::StringRecord) -> bool {
    let first = rec.get(0).unwrap_or("").trim();
    HEADER_WORDS.iter().any(|w| first.eq_ignore_ascii_case(w))
}

/// CSV から取り込んだ行を既存の名簿にマージする。ID が一致する行は上書き (新しい名前・メモに変える)、
/// 無ければ追加する。戻り値は `(新規件数, 上書き件数)`。
/// `fourth_column` が false (3 列の CSV) なら、CSV に無い列 (端末の固定の場所・個人の連絡先) は既存の値を保つ。
/// true なら 4 列目の値 (空なら消す) に置き換える。
pub fn merge_members(
    list: &mut Vec<Member>,
    imported: &[Member],
    fourth_column: bool,
) -> (usize, usize) {
    let mut added = 0;
    let mut updated = 0;
    for m in imported {
        if let Some(existing) = list.iter_mut().find(|x| x.id == m.id) {
            let location = std::mem::take(&mut existing.location);
            let phone = std::mem::take(&mut existing.phone);
            *existing = m.clone();
            if !fourth_column {
                existing.location = location;
                existing.phone = phone;
            }
            updated += 1;
        } else {
            list.push(m.clone());
            added += 1;
        }
    }
    (added, updated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn now() -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 10, 23)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap()
    }

    fn admin() -> Origin {
        Origin {
            user: "hanako".into(),
            host: "pc-admin".into(),
        }
    }

    fn member(id: &str, name: &str, note: &str) -> Member {
        Member {
            id: id.into(),
            name: name.into(),
            note: note.into(),
            ..Default::default()
        }
    }

    #[test]
    fn merge_keeps_fixed_location_and_old_json_without_location_loads() {
        let mut list = vec![Member {
            location: "loc-1".into(),
            ..member("pc-1", "旧名", "")
        }];
        merge_members(&mut list, &[member("pc-1", "新名", "")], false);
        assert_eq!(
            (list[0].name.as_str(), list[0].location.as_str()),
            ("新名", "loc-1")
        );
        let mut users = vec![Member {
            phone: "PHS 4321".into(),
            ..member("taro", "旧名", "")
        }];
        merge_members(&mut users, &[member("taro", "山田 太郎", "")], false);
        assert_eq!(users[0].phone, "PHS 4321", "CSV に無い連絡先は保つ");
        let dir = Directory {
            users,
            ..Default::default()
        };
        assert_eq!(dir.phone_of(" TARO "), "PHS 4321");
        assert_eq!(dir.phone_of("jiro"), "");

        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join(DIRECTORY_FILE),
            r#"{"revision":3,"users":[],"devices":[{"id":"pc-1","name":"a","note":""}]}"#,
        )
        .unwrap();
        let dir = Directory::load(d.path()).unwrap();
        assert_eq!(dir.devices[0].location, "");
        let text = String::from_utf8(to_json(&dir).unwrap()).unwrap();
        assert!(!text.contains("location"), "空なら書かない (古い版と互換)");
    }

    #[test]
    fn missing_file_is_empty_revision_zero() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(Directory::load(d.path()).unwrap(), Directory::default());
    }

    #[test]
    fn save_round_trips_normalized_and_sorted() {
        let d = tempfile::tempdir().unwrap();
        let dir = Directory {
            users: vec![
                member(" Taro ", "山田 太郎", ""),
                member("Hanako", "佐藤 花子", ""),
            ],
            devices: vec![member("PC-0123", "組立 2 班", "")],
            ..Default::default()
        };
        let saved = dir.save(d.path(), &admin(), now()).unwrap();
        assert_eq!(saved.revision, 1);
        let back = Directory::load(d.path()).unwrap();
        assert_eq!(back, saved);
        let ids: Vec<_> = back.users.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["hanako", "taro"]);
        assert_eq!(back.devices[0].id, "pc-0123");
    }

    #[test]
    fn concurrent_admins_are_detected() {
        let d = tempfile::tempdir().unwrap();
        let a = Directory::load(d.path()).unwrap();
        let b = a.clone();
        let mut a2 = a.clone();
        a2.users.push(member("taro", "", ""));
        a2.save(d.path(), &admin(), now()).unwrap();
        let mut b2 = b;
        b2.users.push(member("jiro", "", ""));
        let err = b2.save(d.path(), &admin(), now()).unwrap_err();
        assert!(
            matches!(
                err,
                Error::Conflict {
                    expected: 0,
                    actual: 1,
                    ..
                }
            ),
            "{err}"
        );
        assert_eq!(Directory::load(d.path()).unwrap().users.len(), 1);
    }

    #[test]
    fn duplicates_and_bad_ids_are_rejected() {
        let d = tempfile::tempdir().unwrap();
        let dup = Directory {
            users: vec![member("taro", "", ""), member("TARO", "", "")],
            ..Default::default()
        };
        assert!(dup.save(d.path(), &admin(), now()).is_err());
        let bad = Directory {
            devices: vec![member("a\\b", "", "")],
            ..Default::default()
        };
        assert!(bad.save(d.path(), &admin(), now()).is_err());
        assert!(
            !d.path().join(DIRECTORY_FILE).exists(),
            "失敗したら何も書かない"
        );
    }

    #[test]
    fn name_of_finds_registered_names_only() {
        let dir = Directory {
            users: vec![member("taro", "山田 太郎", ""), member("jiro", "", "")],
            devices: vec![member("pc-0123", "組立 2 班", "")],
            ..Default::default()
        };
        assert_eq!(dir.name_of(Kind::User, "taro"), Some("山田 太郎"));
        assert_eq!(dir.name_of(Kind::User, "TARO"), Some("山田 太郎"));
        assert_eq!(dir.name_of(Kind::Device, "PC-0123"), Some("組立 2 班"));
        assert_eq!(dir.name_of(Kind::User, "jiro"), None, "名前が空");
        assert_eq!(dir.name_of(Kind::User, "hanako"), None, "名簿に無い");
        assert_eq!(
            dir.name_of(Kind::Device, "taro"),
            None,
            "ユーザーと端末は別"
        );
        assert_eq!(Directory::default().name_of(Kind::User, "taro"), None);
    }

    #[test]
    fn broken_file_is_an_error_not_an_empty_list() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(DIRECTORY_FILE), "{ broken").unwrap();
        assert!(matches!(
            Directory::load(d.path()),
            Err(Error::Broken { .. })
        ));
    }

    // -------------------------------------------------------- CSV 取り込み

    #[test]
    fn decode_utf8_bom_is_stripped() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice("taro,山田太郎,メモ".as_bytes());
        assert_eq!(decode_csv_bytes(&bytes), "taro,山田太郎,メモ");
    }

    #[test]
    fn decode_utf8_without_bom() {
        let bytes = "taro,山田太郎,メモ".as_bytes();
        assert_eq!(decode_csv_bytes(bytes), "taro,山田太郎,メモ");
    }

    #[test]
    fn decode_shift_jis_is_recognized() {
        let (cow, _, had_errors) = encoding_rs::SHIFT_JIS.encode("taro,山田太郎,メモ");
        assert!(!had_errors);
        assert_eq!(decode_csv_bytes(&cow), "taro,山田太郎,メモ");
    }

    #[test]
    fn header_row_is_skipped() {
        let csv = "ログオン名,名前,メモ\ntaro,山田太郎,組立";
        let r = import_members_csv(csv.as_bytes(), Kind::User);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.members, vec![member("taro", "山田太郎", "組立")]);
    }

    #[test]
    fn non_header_first_row_is_treated_as_data() {
        let csv = "taro,山田太郎,組立\njiro,鈴木次郎,";
        let r = import_members_csv(csv.as_bytes(), Kind::User);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(
            r.members,
            vec![
                member("taro", "山田太郎", "組立"),
                member("jiro", "鈴木次郎", ""),
            ]
        );
    }

    #[test]
    fn note_column_is_optional() {
        let csv = "ログオン名,名前,メモ\ntaro,山田太郎";
        let r = import_members_csv(csv.as_bytes(), Kind::User);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.members, vec![member("taro", "山田太郎", "")]);
    }

    #[test]
    fn blank_lines_are_silently_skipped() {
        let csv = "ログオン名,名前,メモ\ntaro,山田太郎,\n\njiro,鈴木次郎,";
        let r = import_members_csv(csv.as_bytes(), Kind::User);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.members.len(), 2);
    }

    #[test]
    fn invalid_id_row_is_skipped_and_reported_with_line_number() {
        let csv = "ログオン名,名前,メモ\ntaro,山田太郎,\na/b,不正,\njiro,鈴木次郎,";
        let r = import_members_csv(csv.as_bytes(), Kind::User);
        assert_eq!(
            r.members,
            vec![
                member("taro", "山田太郎", ""),
                member("jiro", "鈴木次郎", ""),
            ]
        );
        assert_eq!(r.errors.len(), 1);
        assert_eq!(r.errors[0].line, 3, "見出し行を含む物理行番号");
    }

    #[test]
    fn all_rows_invalid_leaves_members_empty() {
        let csv = "ログオン名,名前,メモ\na/b,不正1,\nc:d,不正2,";
        let r = import_members_csv(csv.as_bytes(), Kind::User);
        assert!(r.members.is_empty());
        assert_eq!(r.errors.len(), 2);
    }

    #[test]
    fn merge_adds_new_and_overwrites_existing() {
        let mut list = vec![member("taro", "旧名", "旧メモ")];
        let imported = vec![member("taro", "新名", "新メモ"), member("jiro", "次郎", "")];
        let (added, updated) = merge_members(&mut list, &imported, false);
        assert_eq!((added, updated), (1, 1));
        assert_eq!(list.len(), 2);
        assert_eq!(
            list.iter().find(|m| m.id == "taro").unwrap(),
            &member("taro", "新名", "新メモ")
        );
    }

    #[test]
    fn merge_duplicate_id_within_import_last_one_wins() {
        let mut list = Vec::new();
        let imported = vec![member("taro", "1回目", ""), member("taro", "2回目", "")];
        merge_members(&mut list, &imported, false);
        assert_eq!(list, vec![member("taro", "2回目", "")]);
    }

    /// 2026-12 Ken 依頼: 名簿をまとめて書き出し、直して取り込み直す
    #[test]
    fn exported_users_csv_round_trips_with_phone() {
        let users = vec![
            Member {
                phone: "PHS 1234".into(),
                ..member("taro", "山田 太郎", "組立, 2 班")
            },
            member("jiro", "鈴木 次郎", ""),
        ];
        let bytes = export_members_csv(&users, Kind::User, |s| s.to_string());
        assert!(bytes.starts_with(b"\xEF\xBB\xBF"), "Excel 用の BOM");
        let text = String::from_utf8(bytes[3..].to_vec()).unwrap();
        assert!(
            text.starts_with("ログオン名,名前,メモ,連絡先\r\n"),
            "{text}"
        );
        assert!(
            text.contains("\"組立, 2 班\""),
            "カンマを含む値は囲む: {text}"
        );
        let r = import_members_csv(&bytes, Kind::User);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert!(r.has_fourth_column);
        assert_eq!(r.members, users);
    }

    #[test]
    fn exported_devices_csv_writes_place_name_and_reads_it_back_raw() {
        let devices = vec![
            Member {
                location: "loc-1".into(),
                ..member("pc-0123", "受付", "")
            },
            member("pc-0124", "", ""),
        ];
        let bytes = export_members_csv(&devices, Kind::Device, |id| {
            if id == "loc-1" {
                "2F 加工場".into()
            } else {
                id.into()
            }
        });
        let text = String::from_utf8(bytes[3..].to_vec()).unwrap();
        assert_eq!(
            text,
            "コンピューター名,名前,メモ,場所\r\npc-0123,受付,,2F 加工場\r\npc-0124,,,\r\n"
        );
        let r = import_members_csv(&bytes, Kind::Device);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.members[0].location, "2F 加工場", "ID への変換は管理画面");
        assert_eq!(r.members[0].phone, "");
    }

    #[test]
    fn fourth_column_replaces_phone_but_three_columns_keep_it() {
        let base = || {
            vec![Member {
                phone: "PHS 4321".into(),
                ..member("taro", "旧名", "")
            }]
        };
        let three = import_members_csv("taro,山田 太郎,".as_bytes(), Kind::User);
        assert!(!three.has_fourth_column);
        let mut list = base();
        merge_members(&mut list, &three.members, three.has_fourth_column);
        assert_eq!(list[0].phone, "PHS 4321");

        let four = import_members_csv(
            "ログオン名,名前,メモ,連絡先\ntaro,山田 太郎,,\n".as_bytes(),
            Kind::User,
        );
        assert!(four.has_fourth_column);
        let mut list = base();
        merge_members(&mut list, &four.members, four.has_fourth_column);
        assert_eq!(list[0].phone, "", "4 列目を空にしたら消す");
        assert_eq!(list[0].name, "山田 太郎");
    }

    #[test]
    fn unknown_place_in_device_csv_is_reported_with_its_line() {
        let csv = "PC名,名前,メモ,場所\npc-1,,,2F 加工場\npc-2,,,3F\npc-3,,,loc-1\npc-4,,,";
        let mut r = import_members_csv(csv.as_bytes(), Kind::Device);
        r.resolve_places(|t| match t {
            "2F 加工場" | "loc-1" => Some("loc-1".to_string()),
            _ => None,
        });
        let got: Vec<_> = r
            .members
            .iter()
            .map(|m| (m.id.as_str(), m.location.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![("pc-1", "loc-1"), ("pc-3", "loc-1"), ("pc-4", "")]
        );
        assert_eq!(r.lines, vec![2, 4, 5]);
        assert_eq!(r.errors.len(), 1);
        assert_eq!(r.errors[0].line, 3);
        assert!(r.errors[0].detail.contains("3F"));
    }

    /// 自動の安全確認の指摘 (2026-12): 書き出した CSV を Excel で開くと `=` で始まる値が数式になる
    #[test]
    fn exported_values_that_look_like_formulas_are_neutralized_and_round_trip() {
        let users = vec![Member {
            phone: "+81 90-0000-0000".into(),
            ..member("taro", "=HYPERLINK(\"http://x\")", "-1")
        }];
        let bytes = export_members_csv(&users, Kind::User, |s| s.to_string());
        let text = String::from_utf8(bytes[3..].to_vec()).unwrap();
        let row = text.lines().nth(1).unwrap();
        assert!(row.contains("\"'=HYPERLINK(\"\"http://x\"\")\""), "{row}");
        assert!(row.contains(",'-1,"), "{row}");
        assert!(row.ends_with(",'+81 90-0000-0000"), "{row}");
        let r = import_members_csv(&bytes, Kind::User);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.members, users, "取り込むと元の値に戻る");
        // 数式の頭でない ' は人が書いた値なので残す
        let r = import_members_csv("taro,'山田,".as_bytes(), Kind::User);
        assert_eq!(r.members[0].name, "'山田");
    }
}

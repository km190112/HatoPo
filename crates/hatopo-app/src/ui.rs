//! 画面: デスクトップのマスコット (透過・最前面) と、通知の一覧の窓と、タスクトレイ。

use crate::assets::{self, Pose, Rgba, Tray};
use crate::place::{self, Screen};
use crate::worker::{Cmd, Flash, SharedRef, UiMsg};
use eframe::egui::{
    self, Align, Align2, Color32, ColorImage, CornerRadius, FontId, Layout, Margin, Pos2, Rect,
    RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2, ViewportBuilder,
    ViewportCommand, ViewportId,
};
use hatopo_core::{Away, Board, Directory, Extension, Kind, MASCOT_SCALES, Notice, Origin, Person};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// 100% のときのマスコットの窓の大きさ
pub const MASCOT_SIZE: [f32; 2] = [220.0, 210.0];
const LIST_SIZE: [f32; 2] = [560.0, 640.0];
/// 文字とプルダウン・ボタンを 1 行に並べるときの行の高さ (中央でそろえるため)
const ROW_CONTROL_HEIGHT: f32 = 30.0;
/// 一覧の窓のタイトルバーと枠 (見えない縁を含む) の分。位置は外形、大きさは中身で指定するため
const LIST_FRAME: [f32; 2] = [16.0, 48.0];
/// 画面の構成が変わってから、マスコットを定位置へ戻すまで待つ時間 (Windows が窓を動かし終えるのを待つ)
const SETTLE: Duration = Duration::from_millis(1500);
/// exe に埋め込んである絵の名前 (鳩の巣に無くても選べる)
const BUILTIN_CHARACTER: &str = "HatoPoBlue";
const REPO_URL: &str = "https://github.com/km190112/HatoPo";
const LICENSE_URL: &str = "https://github.com/km190112/HatoPo/blob/main/LICENSE";
const NOTICES_URL: &str = "https://github.com/km190112/HatoPo/blob/main/THIRD-PARTY-NOTICES.md";
/// マスコットを隠すときは画面の外へ出す。窓を消すと画面の更新が止まり、トレイも止まるため
const OFFSCREEN: [f32; 2] = [-32000.0, -32000.0];
const FLASH_FOR: Duration = Duration::from_secs(5);
const BUBBLE_FOR: Duration = Duration::from_secs(12);

const BLUE: Color32 = Color32::from_rgb(0x1E, 0x63, 0xD0);
const BLUE_SOFT: Color32 = Color32::from_rgb(0xE6, 0xEF, 0xFC);
const INK: Color32 = Color32::from_rgb(0x1A, 0x24, 0x36);
const MUTED: Color32 = Color32::from_rgb(0x5A, 0x67, 0x7D);
const RED: Color32 = Color32::from_rgb(0xD9, 0x3A, 0x36);
const AMBER_BG: Color32 = Color32::from_rgb(0xFF, 0xF3, 0xD6);
const RED_BG: Color32 = Color32::from_rgb(0xFD, 0xE7, 0xE6);

/// 一覧の窓の中身。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    List,
    /// 著作権・ライセンス
    About,
    /// 場所ごとの内線といる人
    Locations,
}

pub struct App {
    shared: SharedRef,
    cmd_tx: Sender<Cmd>,
    ui_rx: Receiver<UiMsg>,
    loft_root: PathBuf,
    character: String,
    /// 選べるキャラクター (鳩の巣にあるもの + 同梱の絵 + 今選んでいるもの)
    char_names: Vec<String>,
    /// 自分で選んだキャラクター (None は管理者の設定に合わせる)
    char_chosen: Option<String>,
    /// トレイのメニューに今並べている内容 (変わったら作り直す)
    char_menu_shown: Option<(Vec<String>, Option<String>)>,
    char_menu: Option<Submenu>,
    char_items: Vec<(Option<String>, CheckMenuItem)>,
    /// 一覧の窓に何を見せているか
    view: View,
    /// 裏方に［場所と内線］を読ませているか (開いた瞬間に今すぐ確認を頼むため)
    board_wanted: bool,
    /// ［場所と内線］の検索欄
    board_query: String,
    /// 自分のログオン名 (［場所と内線］で「あなたは今」を出す)
    me_user: String,
    /// 前に見たモニターの構成 (変わったらケーブルの抜き挿しなど)
    monitors: Option<Vec<crate::win::Monitor>>,
    /// マスコットの窓 (実ピクセルで位置を見て動かすために覚える)
    mascot_hwnd: Option<isize>,
    /// 起動後の最初の配置を診断ログに書いたか
    logged_start: bool,
    /// この時刻になったらマスコットを定位置へ戻す
    relocate_at: Option<Instant>,
    poses: HashMap<Pose, TextureHandle>,
    tray_imgs: HashMap<Tray, Rgba>,
    tray: Option<TrayIcon>,
    /// トレイの「大きさ」の各項目 (チェックを今の大きさに合わせる)
    scale_items: Vec<(u32, CheckMenuItem)>,
    /// トレイの「今日の居場所」と、最後に合わせた (使えるか, 今の申告)
    away_menu: Option<Submenu>,
    away_shown: Option<(bool, Option<(Away, chrono::NaiveDateTime)>)>,
    /// 窓に当てた大きさ (%)。変わったら窓の大きさと位置を直す
    scale_applied: Option<u32>,
    /// Ctrl + ホイールで最後に段を変えた時刻 (1 回の操作で何段も進まないように)
    last_zoom_step: Option<Instant>,
    tray_key: (Tray, usize, String),
    show_list: bool,
    focus_list: bool,
    open: Option<String>,
    confirm: Option<String>,
    bubble_since: Option<(String, Instant)>,
    last_bubble_key: String,
    last_pos: Option<Pos2>,
    pos_dirty_since: Option<Instant>,
    hidden_applied: Option<bool>,
    window_icon: egui::IconData,
    restart_exe: Option<PathBuf>,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        shared: SharedRef,
        cmd_tx: Sender<Cmd>,
        ui_tx: Sender<UiMsg>,
        ui_rx: Receiver<UiMsg>,
        loft_root: PathBuf,
        restart_exe: Option<PathBuf>,
    ) -> App {
        setup_fonts(&cc.egui_ctx);
        setup_style(&cc.egui_ctx);
        let character = {
            let s = shared.lock().unwrap();
            s.local
                .character
                .clone()
                .unwrap_or_else(|| s.snap.settings.character.clone())
        };
        let mut app = App {
            shared,
            cmd_tx: cmd_tx.clone(),
            ui_rx,
            loft_root,
            character: String::new(),
            char_names: Vec::new(),
            char_chosen: None,
            char_menu_shown: None,
            char_menu: None,
            char_items: Vec::new(),
            view: View::List,
            board_wanted: false,
            board_query: String::new(),
            me_user: Origin::current().user,
            monitors: None,
            mascot_hwnd: None,
            logged_start: false,
            relocate_at: None,
            poses: HashMap::new(),
            tray_imgs: HashMap::new(),
            tray: None,
            scale_items: Vec::new(),
            away_menu: None,
            away_shown: None,
            scale_applied: None,
            last_zoom_step: None,
            tray_key: (Tray::Inactive, usize::MAX, String::new()),
            show_list: false,
            focus_list: false,
            open: None,
            confirm: None,
            bubble_since: None,
            last_bubble_key: String::new(),
            last_pos: None,
            pos_dirty_since: None,
            hidden_applied: None,
            window_icon: window_icon(),
            restart_exe,
        };
        app.load_character(&cc.egui_ctx, &character);
        if let Some(t) = build_tray(&cc.egui_ctx, ui_tx, cmd_tx, &app.tray_imgs) {
            app.tray = Some(t.tray);
            app.scale_items = t.scales;
            app.away_menu = Some(t.away);
            app.char_menu = Some(t.characters);
        }
        app
    }

    fn character_dir(&self, name: &str) -> Option<PathBuf> {
        let d = self.loft_root.join("character_icon").join(name);
        d.is_dir().then_some(d)
    }

    fn load_character(&mut self, ctx: &egui::Context, name: &str) {
        let dir = self.character_dir(name);
        for p in Pose::ALL {
            let img = assets::load_pose(dir.as_deref(), p);
            let tex = ctx.load_texture(
                format!("pose-{}", p.file_stem()),
                ColorImage::from_rgba_unmultiplied(
                    [img.width as usize, img.height as usize],
                    &img.pixels,
                ),
                TextureOptions::LINEAR,
            );
            self.poses.insert(p, tex);
        }
        for t in Tray::ALL {
            self.tray_imgs
                .insert(t, assets::load_tray(dir.as_deref(), t));
        }
        self.character = name.to_string();
        self.tray_key.1 = usize::MAX; // トレイを描き直させる
    }

    fn handle_messages(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.ui_rx.try_recv() {
            match m {
                UiMsg::OpenList => {
                    self.show_list = true;
                    self.focus_list = true;
                    self.view = View::List;
                }
                UiMsg::OpenAbout => {
                    self.show_list = true;
                    self.focus_list = true;
                    self.view = View::About;
                }
                UiMsg::OpenLocations => {
                    self.show_list = true;
                    self.focus_list = true;
                    self.view = View::Locations;
                }
                UiMsg::SetCharacter(c) => self.set_character(c),
                UiMsg::ToggleMascot => {
                    let mut s = self.shared.lock().unwrap();
                    s.local.mascot_hidden = !s.local.mascot_hidden;
                    s.local.save();
                }
                UiMsg::SetScale(p) => self.set_scale(p),
                UiMsg::SetAway(a, minutes) => self.set_away(a, minutes),
                UiMsg::Quit => ctx.send_viewport_cmd(ViewportCommand::Close),
                UiMsg::Restart => {
                    if let Some(exe) = &self.restart_exe
                        && crate::boot::spawn(exe, Some(std::process::id())).is_ok()
                    {
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    }
                }
            }
        }
    }

    /// マスコットの大きさを自分の PC に覚える (管理者の既定より優先)。
    fn set_scale(&mut self, pct: u32) {
        let mut s = self.shared.lock().unwrap();
        s.local.mascot_scale = Some(clamp_scale(pct));
        s.local.save();
    }

    /// 「今日の居場所」を申告し (None で外す)、すぐ確認させる (裏方が居場所を書き直す)。
    fn set_away(&mut self, away: Option<Away>, minutes: Option<i64>) {
        {
            let mut s = self.shared.lock().unwrap();
            s.local
                .set_away(away, minutes, chrono::Local::now().naive_local());
            s.local.save();
        }
        self.away_shown = None;
        let _ = self.cmd_tx.send(Cmd::Refresh);
    }

    /// トレイの「今日の居場所」を、場所と内線を使っているか・今の申告に合わせる (見出しに今の申告を出す)。
    fn sync_away_menu(&mut self, enabled: bool, away: Option<(Away, chrono::NaiveDateTime)>) {
        let shown = (enabled, away);
        if self.away_shown == Some(shown) {
            return;
        }
        if let Some(menu) = &self.away_menu {
            menu.set_enabled(enabled);
            menu.set_text(away_menu_title(away.filter(|_| enabled)));
        }
        self.away_shown = Some(shown);
    }

    /// 自分のキャラクターを覚える (管理者の既定より優先)。None で管理者の設定に戻す。
    fn set_character(&mut self, name: Option<String>) {
        let mut s = self.shared.lock().unwrap();
        s.local.character = name;
        s.local.save();
        // トレイのチェックは押した瞬間に OS が切り替えるので、同じ項目を押したときも描き直させる
        self.char_menu_shown = None;
    }

    /// トレイの「キャラクター」の中身を、選べるものと今の選択に合わせる。
    fn sync_character_menu(&mut self) {
        let shown = (self.char_names.clone(), self.char_chosen.clone());
        if self.char_menu_shown.as_ref() == Some(&shown) {
            return;
        }
        let Some(menu) = &self.char_menu else {
            return;
        };
        let same_names = self
            .char_menu_shown
            .as_ref()
            .is_some_and(|(n, _)| *n == shown.0);
        if !same_names {
            for (_, it) in self.char_items.drain(..) {
                let _ = menu.remove(&it);
            }
            let mut items = vec![(
                None,
                CheckMenuItem::with_id("char-default", "管理者の設定に合わせる", true, false, None),
            )];
            for n in &shown.0 {
                items.push((
                    Some(n.clone()),
                    CheckMenuItem::with_id(format!("char:{n}"), n, true, false, None),
                ));
            }
            for (_, it) in &items {
                let _ = menu.append(it);
            }
            self.char_items = items;
        }
        for (name, it) in &self.char_items {
            it.set_checked(*name == shown.1);
        }
        self.char_menu_shown = Some(shown);
    }

    /// 画面の構成が変わったら、落ち着いてからメイン画面の右下 (定位置) へ戻す。
    /// 構成が同じでも、マスコットがどのモニターからも見えなくなっていたら戻す。
    fn keep_mascot_on_screen(&mut self, ctx: &egui::Context, scale_pct: u32, hidden: bool) {
        let mons = crate::win::monitors();
        if mons.is_empty() {
            return;
        }
        let changed = self.monitors.as_ref().is_some_and(|m| *m != mons);
        self.monitors = Some(mons.clone());
        if changed {
            if hidden {
                // 隠している間に変わったら、次に出すときは定位置から
                let mut s = self.shared.lock().unwrap();
                s.local.mascot_pos = None;
                s.local.save();
            } else {
                self.relocate_at = Some(Instant::now() + SETTLE);
            }
        }
        if hidden {
            return;
        }
        // 位置は egui の点ではなく Win32 の実ピクセルで見る。モニターごとに拡大率が違うと、
        // 点への換算 (今の窓の拡大率で割る) がずれて、窓が画面の外へ出たまま気づけなかった
        if self.mascot_hwnd.is_none() {
            self.mascot_hwnd = crate::win::find_window("HatoPo");
        }
        let Some(hwnd) = self.mascot_hwnd else {
            return;
        };
        let Some(r) = crate::win::window_rect(hwnd) else {
            self.mascot_hwnd = None; // 窓が作り直された。次の回で探し直す
            return;
        };
        let screens = to_screens(&mons, 1.0);
        let win = Rect::from_min_max(
            Pos2::new(r[0] as f32, r[1] as f32),
            Pos2::new(r[2] as f32, r[3] as f32),
        );
        let want_w = mascot_size(scale_pct).x;
        let k = if want_w > 0.0 && win.width() > 0.0 {
            win.width() / want_w
        } else {
            1.0
        };
        if !self.logged_start {
            self.logged_start = true;
            log_monitors("start", &mons, r, ctx.pixels_per_point());
        }
        let due = self.relocate_at.is_some_and(|t| Instant::now() >= t);
        // 動かしている最中 (位置が変わって 1 秒以内) は、置き去り扱いにしない
        let lost = self.relocate_at.is_none()
            && self.pos_dirty_since.is_none()
            && place::rescue_px(win, &screens, k).is_some();
        if due || lost {
            self.relocate_at = None;
            if let Some(p) = place::primary(&screens) {
                let pos = place::corner_position_px(p.work, win.size(), k);
                let moved = crate::win::move_window(hwnd, pos.x as i32, pos.y as i32);
                log_monitors(
                    if lost {
                        "lost->moved"
                    } else {
                        "changed->moved"
                    },
                    &mons,
                    r,
                    ctx.pixels_per_point(),
                );
                if !moved {
                    log_monitors("move-failed", &mons, r, ctx.pixels_per_point());
                }
            }
        }
    }

    /// 大きさが変わったら、窓の大きさを変え、右下の角が動かないよう位置も直す。
    fn apply_scale(&mut self, ctx: &egui::Context, pct: u32, hidden: bool) {
        if self.scale_applied == Some(pct) {
            return;
        }
        let new_size = mascot_size(pct);
        // 最初の 1 回は窓を作ったときの大きさのままなので動かさない (直前に送った定位置への移動を上書きしてしまう)
        if self.scale_applied.is_some()
            && !hidden
            && let Some(r) = ctx.input(|i| i.viewport().outer_rect)
        {
            let pos = anchored_min(r.min, r.size(), new_size);
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos));
        }
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(new_size));
        for (p, item) in &self.scale_items {
            item.set_checked(*p == pct);
        }
        self.scale_applied = Some(pct);
    }

    fn update_tray(&mut self, state: Tray, count: usize, tip: String) {
        let key = (state, count, tip);
        if key == self.tray_key {
            return;
        }
        if let Some(tray) = &self.tray {
            let base = &self.tray_imgs[&key.0];
            let img = if key.0 == Tray::Unread {
                assets::with_badge(base, key.1)
            } else {
                base.clone()
            };
            if let Ok(icon) = tray_icon::Icon::from_rgba(img.pixels, img.width, img.height) {
                let _ = tray.set_icon(Some(icon));
            }
            let _ = tray.set_tooltip(Some(&key.2));
        }
        self.tray_key = key;
    }

    /// マスコット窓の位置を覚える。ドラッグ中は OS が窓を動かすので、止まってから 1 秒後に保存する。
    fn remember_position(&mut self, ctx: &egui::Context, hidden: bool) {
        if hidden {
            return;
        }
        let Some(r) = ctx.input(|i| i.viewport().outer_rect) else {
            return;
        };
        if self.last_pos != Some(r.min) {
            if self.last_pos.is_some() {
                self.pos_dirty_since = Some(Instant::now());
            }
            self.last_pos = Some(r.min);
        }
        if let Some(t) = self.pos_dirty_since
            && t.elapsed() > Duration::from_secs(1)
        {
            let mut s = self.shared.lock().unwrap();
            s.local.mascot_pos = Some([r.min.x, r.min.y]);
            s.local.save();
            self.pos_dirty_since = None;
        }
    }
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_messages(ctx);
        // 表示に要るものをまとめて写し取り、ロックを長く持たない
        let away = self
            .shared
            .lock()
            .unwrap()
            .local
            .current_away(chrono::Local::now().naive_local());
        let (snap, pending, unseen, hidden, saved_pos, my_scale, chosen) = {
            let s = self.shared.lock().unwrap();
            (
                s.snap.clone(),
                s.pending(),
                s.has_unseen(),
                s.local.mascot_hidden,
                s.local.mascot_pos,
                s.local.mascot_scale,
                s.local.character.clone(),
            )
        };
        let scale_pct = clamp_scale(my_scale.unwrap_or(snap.settings.mascot_scale));
        // ［場所と内線］を開いている間だけ裏方に全員の居場所を読ませる。開いた瞬間は今すぐ確認
        if !snap.settings.locations_enabled && self.view == View::Locations {
            self.view = View::List;
        }
        let want_board = self.show_list && self.view == View::Locations;
        if want_board != self.board_wanted {
            self.board_wanted = want_board;
            self.shared.lock().unwrap().want_board = want_board;
            if want_board {
                let _ = self.cmd_tx.send(Cmd::Refresh);
            }
        }
        // 自分で選んだ絵が先。選んでいなければ管理者の設定 (読めてから)
        let want_character = chosen
            .clone()
            .unwrap_or_else(|| snap.settings.character.clone());
        if want_character != self.character && (snap.loaded || chosen.is_some()) {
            self.load_character(ctx, &want_character);
        }
        self.char_names = character_choices(&snap.characters, chosen.as_deref());
        self.char_chosen = chosen;
        self.sync_character_menu();
        self.sync_away_menu(snap.settings.locations_enabled, away);

        // --- マスコットの表示/非表示 ---
        let hidden = hidden || !snap.settings.show_mascot;
        if self.hidden_applied != Some(hidden) {
            let pos = if hidden {
                OFFSCREEN
            } else {
                saved_pos.unwrap_or_else(|| default_position(ctx, scale_pct))
            };
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos.into()));
            ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(hidden));
            self.hidden_applied = Some(hidden);
            self.last_pos = None;
        }
        self.apply_scale(ctx, scale_pct, hidden);
        self.keep_mascot_on_screen(ctx, scale_pct, hidden);
        self.remember_position(ctx, hidden);

        // --- 状態の決定 ---
        let flash = snap
            .flash
            .filter(|(_, t)| t.elapsed() < FLASH_FOR)
            .map(|(f, _)| f);
        let pose = match (snap.loaded, flash) {
            (false, _) => Pose::Idle,
            (_, Some(Flash::AllDone)) => Pose::Celebrate,
            (_, Some(Flash::Done)) => Pose::Happy,
            _ if !snap.online => Pose::Puzzled,
            _ if pending > 0 && unseen => Pose::Letter,
            _ if pending > 0 => Pose::LetterCalm,
            _ => Pose::Idle,
        };
        let bubble = match flash {
            Some(Flash::AllDone) => Some("ぜんぶ完了！おつかれさま"),
            Some(Flash::Done) => Some("完了しました！"),
            None if snap.loaded && !snap.online => Some("鳩の巣に繋がらないよ…"),
            None if pending > 0 && unseen => Some("HatoPoからの便りです！"),
            None => None,
        };
        let key = bubble.unwrap_or_default().to_string();
        if key != self.last_bubble_key {
            self.last_bubble_key = key.clone();
            self.bubble_since = (!key.is_empty()).then(|| (key, Instant::now()));
        }

        let (tray_state, tip) = if !snap.loaded {
            (Tray::Inactive, "HatoPo — 確認しています".to_string())
        } else if !snap.online {
            (Tray::Error, "HatoPo — 鳩の巣に繋がりません".to_string())
        } else if pending > 0 {
            (Tray::Unread, format!("HatoPo — 未完了の便り {pending} 件"))
        } else {
            (Tray::Normal, "HatoPo — 便りはありません".to_string())
        };
        self.update_tray(tray_state, pending, tip);

        // --- マスコット ---
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| self.mascot(ui, pose, pending, scale_pct));

        // --- 一覧の窓 ---
        if self.show_list {
            self.list_window(ctx, &snap, hidden, scale_pct);
        }

        // 吹き出しの消灯や完了の喜びを時間で戻すため、ゆっくり描き直す
        ctx.request_repaint_after(Duration::from_millis(500));
    }
}

impl App {
    fn mascot(&mut self, ui: &mut egui::Ui, pose: Pose, pending: usize, scale_pct: u32) {
        let k = scale_pct as f32 / 100.0;
        let full = ui.max_rect();
        let tex = &self.poses[&pose];
        let size = tex.size_vec2();
        // 絵ごとに大きさが違うので、100% で高さ 130・幅 150 に収まるようにそろえてから倍率を掛ける
        let fit = (130.0 * k / size.y).min(150.0 * k / size.x);
        let img_size = size * fit;
        let img_rect = Rect::from_min_size(
            Pos2::new(
                full.right() - img_size.x - 8.0 * k,
                full.bottom() - img_size.y - 4.0 * k,
            ),
            img_size,
        );
        let painter = ui.painter();
        painter.image(
            tex.id(),
            img_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );

        if pending > 0 {
            // バッジは小さくしすぎると数字が読めないので 75% より小さくしない
            let b = k.max(0.75);
            let c = Pos2::new(img_rect.right() - 10.0 * b, img_rect.top() + 12.0 * b);
            painter.circle(c, 13.0 * b, RED, Stroke::new(2.0_f32, Color32::WHITE));
            let label = if pending > 99 {
                "99+".to_string()
            } else {
                pending.to_string()
            };
            painter.text(
                c,
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(14.0 * b),
                Color32::WHITE,
            );
        }

        let resp = ui.interact(img_rect, ui.id().with("mascot"), Sense::click_and_drag());
        if resp.drag_started_by(egui::PointerButton::Primary) {
            ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
        }
        if resp.clicked() {
            self.show_list = !self.show_list;
            self.focus_list = self.show_list;
            self.view = View::List;
        }
        let hovered = resp.hovered();
        // マスコットの上で Ctrl + ホイール: 1 段ずつ大きく / 小さく
        if hovered {
            let zoom = ui.input(|i| i.zoom_delta());
            let settled = self
                .last_zoom_step
                .is_none_or(|t| t.elapsed() > Duration::from_millis(300));
            if zoom != 1.0 && settled {
                self.last_zoom_step = Some(Instant::now());
                let next = step_scale(scale_pct, zoom > 1.0);
                if next != scale_pct {
                    self.set_scale(next);
                }
            }
        }
        resp.context_menu(|ui| {
            ui.menu_button("大きさ", |ui| {
                for p in MASCOT_SCALES {
                    if ui.radio(p == scale_pct, format!("{p}%")).clicked() {
                        self.set_scale(p);
                        ui.close();
                    }
                }
                ui.label(
                    RichText::new("Ctrl + ホイールでも変えられます")
                        .small()
                        .color(MUTED),
                );
            });
            ui.menu_button("キャラクター", |ui| {
                let mut pick = None;
                if ui
                    .radio(self.char_chosen.is_none(), "管理者の設定に合わせる")
                    .clicked()
                {
                    pick = Some(None);
                }
                for n in &self.char_names {
                    if ui
                        .radio(self.char_chosen.as_deref() == Some(n.as_str()), n)
                        .clicked()
                    {
                        pick = Some(Some(n.clone()));
                    }
                }
                if let Some(c) = pick {
                    self.set_character(c);
                    ui.close();
                }
            });
            if ui.button("一覧を開く").clicked() {
                self.show_list = true;
                self.focus_list = true;
                self.view = View::List;
                ui.close();
            }
            if ui.button("今すぐ確認").clicked() {
                let _ = self.cmd_tx.send(Cmd::Refresh);
                ui.close();
            }
            if ui.button("マスコットを隠す").clicked() {
                let mut s = self.shared.lock().unwrap();
                s.local.mascot_hidden = true;
                s.local.save();
                ui.close();
            }
        });

        let text = match &self.bubble_since {
            Some((t, since)) if since.elapsed() < BUBBLE_FOR => Some(t.clone()),
            _ if hovered && pending > 0 => Some(format!("未完了の便りが {pending} 件")),
            _ if hovered => Some("クリックで一覧".to_string()),
            _ => None,
        };
        if let Some(t) = text {
            draw_bubble(ui, full, img_rect, &t, k);
        }
    }

    fn list_window(
        &mut self,
        ctx: &egui::Context,
        snap: &crate::worker::Snapshot,
        hidden: bool,
        scale_pct: u32,
    ) {
        let id = ViewportId::from_hash_of("hatopo-list");
        let (pos, size) = list_geometry(ctx, hidden, scale_pct);
        let pos = [pos.x, pos.y];
        // 開く操作のとき (既に開いていて前に出すときも) マスコットのそばへ置き直す
        let place_now = self.focus_list;
        let builder = ViewportBuilder::default()
            .with_title("HatoPo — 便りの一覧")
            .with_position(pos)
            .with_inner_size(size)
            .with_min_inner_size([380.0, 320.0])
            .with_icon(self.window_icon.clone());
        if self.focus_list {
            // 開くたびにマスコットのそばへ出す (既に開いていて後ろに隠れていても戻ってくる)
            ctx.send_viewport_cmd_to(id, ViewportCommand::OuterPosition(pos.into()));
            ctx.send_viewport_cmd_to(id, ViewportCommand::Visible(true));
            ctx.send_viewport_cmd_to(id, ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd_to(id, ViewportCommand::Focus);
            self.focus_list = false;
        }
        ctx.show_viewport_immediate(id, builder, |ctx, _class| {
            if ctx.input(|i| i.viewport().close_requested()) {
                self.show_list = false;
                return;
            }
            if place_now {
                // 作った直後の窓には外から送った命令が届かないことがあるので、窓の中からも位置を指定する
                ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos.into()));
            }
            egui::TopBottomPanel::top("status")
                .frame(
                    egui::Frame::new()
                        .fill(BLUE_SOFT)
                        .inner_margin(Margin::symmetric(14, 10)),
                )
                .show(ctx, |ui| self.status_bar(ui, snap));
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::new()
                        .fill(Color32::from_rgb(0xF7, 0xF9, 0xFD))
                        .inner_margin(Margin::symmetric(14, 10)),
                )
                .show(ctx, |ui| self.list_body(ui, snap));
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui, snap: &crate::worker::Snapshot) {
        ui.horizontal(|ui| {
            let (dot, text) = if !snap.loaded {
                (MUTED, "確認しています…".to_string())
            } else if snap.online {
                (
                    Color32::from_rgb(0x2E, 0x9E, 0x5B),
                    format!(
                        "鳩の巣に接続中 ・ 最終確認 {}",
                        snap.checked_at
                            .map(|t| t.format("%H:%M").to_string())
                            .unwrap_or_default()
                    ),
                )
            } else {
                (RED, "鳩の巣に繋がりません".to_string())
            };
            let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 5.0, dot);
            ui.label(RichText::new(text).color(INK));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("今すぐ確認").clicked() {
                    let _ = self.cmd_tx.send(Cmd::Refresh);
                }
                if self.view != View::List {
                    if ui.button("一覧へ戻る").clicked() {
                        self.view = View::List;
                    }
                } else {
                    if ui.button("HatoPo について").clicked() {
                        self.view = View::About;
                    }
                    if snap.settings.locations_enabled && ui.button("場所と内線").clicked() {
                        self.view = View::Locations;
                    }
                }
            });
        });
    }

    fn list_body(&mut self, ui: &mut egui::Ui, snap: &crate::worker::Snapshot) {
        match self.view {
            View::About => return self.about_body(ui),
            View::Locations => return self.locations_body(ui, snap),
            View::List => {}
        }
        if let Some(reason) = snap.offline_reason.as_ref().filter(|_| !snap.online) {
            banner(
                ui,
                RED_BG,
                &format!("鳩の巣に繋がりません。最後に読めた一覧を表示しています。\n{reason}"),
            );
        }
        if let Some(e) = &snap.action_error {
            banner(ui, RED_BG, e);
        }
        if let Some(w) = &snap.settings_warning {
            banner(ui, AMBER_BG, &format!("{w}\n既定の設定で動いています。"));
        }
        if !snap.broken.is_empty() {
            banner(
                ui,
                AMBER_BG,
                &format!(
                    "読めない通知ファイルが {} 件あります。管理者に知らせてください。\n{}",
                    snap.broken.len(),
                    snap.broken.join("\n")
                ),
            );
        }

        if snap.items.is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                let msg = if snap.loaded {
                    "届いている便りはありません"
                } else {
                    "鳩の巣を確認しています…"
                };
                ui.label(RichText::new(msg).size(16.0).color(MUTED));
                if snap.waiting > 0 {
                    ui.label(
                        RichText::new(format!(
                            "これから届く予定の便りが {} 件あります",
                            snap.waiting
                        ))
                        .color(MUTED),
                    );
                }
            });
            return;
        }

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mut last_kind = None;
                for n in &snap.items {
                    if last_kind != Some(n.target.kind) {
                        last_kind = Some(n.target.kind);
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(section_title(n.target.kind))
                                .size(13.0)
                                .strong()
                                .color(MUTED),
                        );
                        ui.add_space(2.0);
                    }
                    self.card(ui, n, snap);
                    ui.add_space(6.0);
                }
                if snap.waiting > 0 {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(format!(
                            "このほかに、これから届く予定の便りが {} 件あります",
                            snap.waiting
                        ))
                        .color(MUTED),
                    );
                }
            });
    }

    /// 場所ごとの内線と、そこにいる人。管理者が HatoPoAdmin で登録した場所を、各 PC の報告で振り分ける。
    fn locations_body(&mut self, ui: &mut egui::Ui, snap: &crate::worker::Snapshot) {
        if let Some(e) = &snap.board_error {
            banner(ui, AMBER_BG, e);
        }
        let Some(board) = &snap.board else {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("場所と内線を読み込んでいます…").color(MUTED));
            });
            return;
        };
        let here = my_location(board, &self.me_user);
        let away = self
            .shared
            .lock()
            .unwrap()
            .local
            .current_away(chrono::Local::now().naive_local());
        let mut chosen: Option<UiMsg> = None;
        aligned_row(ui, |ui| {
            ui.label(RichText::new("あなたは今").color(MUTED));
            ui.label(
                RichText::new(here.unwrap_or("場所が分かりません"))
                    .strong()
                    .size(15.0)
                    .color(INK),
            );
            // 右端に「今日の居場所」と［申告を外す］(右から置くので、右端の［申告を外す］が先)
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(away.is_some(), egui::Button::new("申告を外す"))
                    .on_hover_text("ネットワークでの判定に戻します")
                    .clicked()
                {
                    chosen = Some(UiMsg::SetAway(None, None));
                }
                egui::ComboBox::from_id_salt("away-combo")
                    .selected_text(away_combo_text(away))
                    .width(170.0)
                    // 8 つの選択肢が全部見える高さ (既定は途中で切れてスクロールになる)
                    .height(320.0)
                    .show_ui(ui, |ui| {
                        for (id, label) in AWAY_CHOICES {
                            if ui.selectable_label(false, *label).clicked() {
                                chosen = away_msg(id);
                            }
                        }
                    })
                    .response
                    .on_hover_text(
                        "在宅・外出・会議・休みを申告します (時間か日付が変わると外れます)",
                    );
            });
        });
        if let Some(UiMsg::SetAway(a, minutes)) = chosen {
            self.set_away(a, minutes);
        }
        ui.label(
            RichText::new("PC の場所です。ご本人が PC のそばにいるとは限りません。")
                .small()
                .color(MUTED),
        );
        ui.label(
            RichText::new(format!(
                "灰色の人は {} 分以上報告がありません (PC が止まっているかもしれません)。\
                 在宅・外出・会議・休みは、右上の「今日の居場所」かトレイで選べます。",
                snap.settings.location_stale_minutes()
            ))
            .small()
            .color(MUTED),
        );
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("探す").color(MUTED));
            ui.add(
                egui::TextEdit::singleline(&mut self.board_query)
                    .hint_text("名前・場所・内線番号")
                    .desired_width(220.0),
            );
            if !self.board_query.is_empty() && ui.small_button("消す").clicked() {
                self.board_query.clear();
            }
        });
        let filtered = filter_board(board, &self.board_query);
        let board = &filtered;
        if !self.board_query.trim().is_empty() && board.cards.is_empty() && board.unknown.is_empty()
        {
            ui.label(RichText::new("見つかりません。").color(MUTED));
        }
        ui.add_space(6.0);
        if snap.board.as_ref().is_some_and(|b| b.cards.is_empty()) {
            banner(
                ui,
                AMBER_BG,
                "場所がまだ登録されていません。管理者が HatoPoAdmin の［場所と内線］で登録します。",
            );
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for c in &board.cards {
                    location_card(
                        ui,
                        &c.location.name,
                        &c.location.note,
                        &c.location.extensions,
                        &c.people,
                        here == Some(c.location.name.as_str()),
                    );
                    ui.add_space(6.0);
                }
                if !board.unknown.is_empty() {
                    location_card(
                        ui,
                        "場所が分からない人",
                        "登録されていないネットワークにいるか、社外です。",
                        &[],
                        &board.unknown,
                        false,
                    );
                }
            });
    }

    /// 著作権・ライセンス・GitHub へのリンク。
    fn about_body(&mut self, ui: &mut egui::Ui) {
        let mut open = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.label(
                    RichText::new(format!("HatoPo  v{}", env!("CARGO_PKG_VERSION")))
                        .size(20.0)
                        .strong()
                        .color(INK),
                );
                ui.label(RichText::new("いつでも、あなたのデスクトップに。小さな伝書鳩").color(MUTED));
                ui.add_space(10.0);

                about_section(ui, "著作権", |ui| {
                    ui.label("Copyright (c) 2026 km190112");
                });
                about_section(ui, "プログラムのライセンス", |ui| {
                    ui.label("MIT License。ソースコードは GitHub で公開しています。");
                });
                about_section(ui, "キャラクター画像", |ui| {
                    ui.label(
                        "HatoPoBlue など同梱のキャラクター画像は MIT License の対象外です。\
                         著作権は作者に帰属し、HatoPo をそのまま動かすために同梱しています。",
                    );
                });
                about_section(ui, "居場所 (場所と内線)", |ui| {
                    ui.label(
                        "管理者が有効にしている場合、この PC のネットワーク (ゲートウェイ・IP アドレス・\
                         Wi-Fi のアクセスポイント) と HatoPo の利用者名を鳩の巣に書き、\
                         ［場所と内線］で全員に「どの場所にいるか」を見せます。\
                         書くのはネットワークが変わったとき・一定の間隔 (既定 15 分)・終了時で、残すのは今いる場所だけです (履歴は残しません)。\
                         トレイの「今日の居場所」で在宅・外出・会議・休みを選ぶと、ネットワークに関わらずその欄に出します (時間か日付が変わると自動で外れます)。",
                    );
                });
                about_section(ui, "使っているオープンソース", |ui| {
                    ui.label(
                        "eframe / egui, image, serde, chrono, tray-icon, \
                         tauri-winrt-notification, windows-sys ほか。\
                         いずれも MIT License または Apache License 2.0 などで公開されているものです。\
                         全部の一覧と各ライセンスは下のリンクにあります。",
                    );
                });
                about_section(ui, "リンク", |ui| {
                    for (label, url) in [
                        ("GitHub (ソースコード・使い方)", REPO_URL),
                        ("ライセンス全文 (LICENSE)", LICENSE_URL),
                        ("使っているライブラリの一覧 (THIRD-PARTY-NOTICES)", NOTICES_URL),
                    ] {
                        let r = ui.link(RichText::new(label).color(BLUE)).on_hover_text(url);
                        if r.clicked() {
                            open = Some(url);
                        }
                    }
                });
            });
        if let Some(url) = open
            && let Err(e) = crate::win::shell_open(url)
        {
            self.shared.lock().unwrap().snap.action_error = Some(e);
        }
    }

    /// 「既読にする / 未読に戻す」。この PC に覚え、鳩の巣へは裏方がすぐ書く (繋がらなければ次の確認で)。
    fn read_button(&self, ui: &mut egui::Ui, id: &str, read: bool) {
        let label = if read {
            "未読に戻す"
        } else {
            "既読にする"
        };
        if ui.button(label).clicked() {
            let mut s = self.shared.lock().unwrap();
            s.local.set_read(id, !read);
            s.local.save();
            drop(s);
            let _ = self.cmd_tx.send(Cmd::Refresh);
        }
    }

    fn card(&mut self, ui: &mut egui::Ui, n: &Notice, snap: &crate::worker::Snapshot) {
        let (read, seen) = {
            let s = self.shared.lock().unwrap();
            (s.local.read.contains(&n.id), s.local.seen.contains(&n.id))
        };
        // 一斉送信は既読にしたら済み (薄く出す)。個別は既読でも完了するまで普通に出す
        let settled = read && !n.can_complete();
        let expanded = self.open.as_deref() == Some(n.id.as_str());
        let today = chrono::Local::now().date_naive();
        let fill = if settled {
            Color32::from_rgb(0xF0, 0xF2, 0xF5)
        } else {
            Color32::WHITE
        };
        let stroke = if !seen && !read {
            Stroke::new(1.5_f32, BLUE)
        } else {
            Stroke::new(1.0_f32, Color32::from_rgb(0xD5, 0xDD, 0xEA))
        };
        egui::Frame::new()
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    // 開閉の印は自前で描く (日本語フォントに ▸ が無く □ に化けたため)
                    let (mark, _) = ui.allocate_exact_size(Vec2::new(12.0, 18.0), Sense::hover());
                    let c = mark.center();
                    let pts = if expanded {
                        vec![
                            c + Vec2::new(-5.0, -3.0),
                            c + Vec2::new(5.0, -3.0),
                            c + Vec2::new(0.0, 4.0),
                        ]
                    } else {
                        vec![
                            c + Vec2::new(-3.0, -5.0),
                            c + Vec2::new(4.0, 0.0),
                            c + Vec2::new(-3.0, 5.0),
                        ]
                    };
                    ui.painter()
                        .add(egui::Shape::convex_polygon(pts, MUTED, Stroke::NONE));
                    let title = RichText::new(&n.title)
                        .size(15.0)
                        .strong()
                        .color(if settled { MUTED } else { INK });
                    let clicked = ui
                        .add(egui::Button::new(title).frame(false).wrap())
                        .clicked();
                    if clicked {
                        if expanded {
                            self.open = None;
                        } else {
                            self.open = Some(n.id.clone());
                            let mut s = self.shared.lock().unwrap();
                            if s.local.seen.insert(n.id.clone()) {
                                s.local.save();
                            }
                        }
                        self.confirm = None;
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if !seen && !read {
                        ui.label(RichText::new("新着").small().strong().color(BLUE));
                    }
                    if read && n.can_complete() {
                        ui.label(RichText::new("既読").small().strong().color(MUTED));
                    }
                    if let Some(d) = n.due {
                        let late = d <= today;
                        ui.label(
                            RichText::new(format!("期限 {}", d.format("%Y/%m/%d")))
                                .small()
                                .color(if late { RED } else { INK }),
                        );
                    }
                    ui.label(
                        RichText::new(format!(
                            "差出人 {} ・ {}",
                            sender_label(&n.created_by, &snap.directory),
                            n.start_at.format("%m/%d %H:%M")
                        ))
                        .small()
                        .color(MUTED),
                    );
                });
                if !expanded {
                    return;
                }
                ui.add_space(6.0);
                if !n.body.is_empty() {
                    ui.add(egui::Label::new(RichText::new(&n.body).color(INK)).selectable(true));
                    ui.add_space(4.0);
                }
                for url in &n.urls {
                    let resp = ui
                        .button(RichText::new(format!("開く: {}", link_label(url))).color(BLUE))
                        .on_hover_text(url);
                    if resp.clicked()
                        && let Err(e) = crate::win::shell_open(url)
                    {
                        self.shared.lock().unwrap().snap.action_error = Some(e);
                    }
                }
                if let Some(end) = n.end_at {
                    ui.label(
                        RichText::new(format!("{} まで表示されます", end.format("%Y/%m/%d %H:%M")))
                            .small()
                            .color(MUTED),
                    );
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if n.can_complete() {
                        let busy = snap.busy.contains(&n.id);
                        if self.confirm.as_deref() == Some(n.id.as_str()) {
                            ui.label("完了にすると一覧から消えます。");
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("完了にする").color(Color32::WHITE),
                                    )
                                    .fill(BLUE),
                                )
                                .clicked()
                            {
                                self.shared.lock().unwrap().snap.busy.insert(n.id.clone());
                                let _ = self.cmd_tx.send(Cmd::Complete(n.id.clone()));
                                self.confirm = None;
                                self.open = None;
                            }
                            if ui.button("やめる").clicked() {
                                self.confirm = None;
                            }
                        } else if busy {
                            ui.label(RichText::new("完了を書き込んでいます…").color(MUTED));
                        } else {
                            if ui.button("完了").clicked() {
                                self.confirm = Some(n.id.clone());
                            }
                            self.read_button(ui, &n.id, read);
                        }
                    } else {
                        self.read_button(ui, &n.id, read);
                        ui.label(
                            RichText::new("全員へのお知らせです。管理者が片付けるまで残ります。")
                                .small()
                                .color(MUTED),
                        );
                    }
                });
            });
    }
}

fn section_title(k: Kind) -> &'static str {
    match k {
        Kind::Broadcast => "全員へのお知らせ",
        Kind::Device => "この PC への便り",
        Kind::User => "あなたへの便り",
    }
}

/// 差出人の表示。名簿に名前があれば `山田 太郎 (taro) ・ 組立 2 班 (pc-0123)`。
/// どちらも名前が無ければ今までどおり `taro (pc-0123)`。
pub fn sender_label(by: &Origin, dir: &Directory) -> String {
    let user = dir.name_of(Kind::User, &by.user);
    let host = dir.name_of(Kind::Device, &by.host);
    if user.is_none() && host.is_none() {
        return format!("{} ({})", by.user, by.host);
    }
    let one = |name: Option<&str>, id: &str| match name {
        Some(name) => format!("{name} ({id})"),
        None => id.to_string(),
    };
    format!("{} ・ {}", one(user, &by.user), one(host, &by.host))
}

/// ボタンに出す短い名前。パスならファイル名、URL ならそのまま。
pub fn link_label(url: &str) -> String {
    let t = url.trim().trim_end_matches(['\\', '/']);
    if t.contains("://") {
        return t.to_string();
    }
    t.rsplit(['\\', '/'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(t)
        .to_string()
}

/// 自分がいる場所の名前。どの場所にも当たらなければ None。
fn my_location<'a>(board: &'a Board, me: &str) -> Option<&'a str> {
    board
        .cards
        .iter()
        .find(|c| c.people.iter().any(|p| p.user.eq_ignore_ascii_case(me)))
        .map(|c| c.location.name.as_str())
}

/// ［場所と内線］の 1 枚。内線は大きく、選択してコピーできる文字にする。
fn location_card(
    ui: &mut egui::Ui,
    name: &str,
    note: &str,
    extensions: &[Extension],
    people: &[Person],
    mine: bool,
) {
    let stroke = if mine {
        Stroke::new(2.0_f32, BLUE)
    } else {
        Stroke::new(1.0_f32, Color32::from_rgb(0xD5, 0xDD, 0xEA))
    };
    egui::Frame::new()
        .fill(Color32::WHITE)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(name).size(15.0).strong().color(INK));
                if mine {
                    ui.label(RichText::new("あなたはここ").small().color(BLUE));
                }
            });
            if !note.is_empty() {
                ui.label(RichText::new(note).small().color(MUTED));
            }
            for e in extensions {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("内線").color(MUTED));
                    ui.add(
                        egui::Label::new(RichText::new(&e.number).size(20.0).strong().color(BLUE))
                            .selectable(true),
                    );
                    if !e.label.is_empty() {
                        ui.label(RichText::new(&e.label).color(MUTED));
                    }
                });
            }
            ui.add_space(2.0);
            if people.is_empty() {
                ui.label(RichText::new("いま HatoPo を使っている人はいません").color(MUTED));
            }
            let now = chrono::Local::now().naive_local();
            for p in people {
                ui.horizontal_wrapped(|ui| {
                    let color = if p.stale { MUTED } else { INK };
                    ui.label(RichText::new(&p.name).color(color));
                    // 個人の連絡先 (PHS・携帯)。選んでコピーできる
                    if !p.phone.is_empty() {
                        ui.label(RichText::new(format!("連絡先 {}", p.phone)).color(BLUE));
                    }
                    ui.label(RichText::new(when_text(p, now)).small().color(MUTED));
                });
            }
        });
}

/// ［場所と内線］の検索。場所 (名前・メモ・内線番号) に当たればその場所の人を全員、
/// 人 (名前・ログオン名・連絡先) に当たればその人だけを残す。空なら全部。大文字小文字は区別しない。
fn filter_board(b: &Board, query: &str) -> Board {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return b.clone();
    }
    let hit = |s: &str| s.to_lowercase().contains(&q);
    let person = |p: &&Person| hit(&p.name) || hit(&p.user) || hit(&p.phone);
    let cards = b
        .cards
        .iter()
        .filter_map(|c| {
            let l = &c.location;
            if hit(&l.name) || hit(&l.note) || l.extensions.iter().any(|e| hit(&e.number)) {
                return Some(c.clone());
            }
            let people: Vec<Person> = c.people.iter().filter(person).cloned().collect();
            (!people.is_empty()).then(|| hatopo_core::Card {
                location: l.clone(),
                people,
            })
        })
        .collect();
    let unknown = b.unknown.iter().filter(person).cloned().collect();
    Board { cards, unknown }
}

/// `09:12 から ・ 最終確認 09:45`。今日でない時刻は日付も付ける。
/// 最終確認が古い人は灰色で出すだけにし、注意書きは画面の上に 1 回だけ出す (1 人ずつ書くと折り返して見づらい Ken 指摘 2026-12-12)。
fn when_text(p: &Person, now: chrono::NaiveDateTime) -> String {
    let t = |at: chrono::NaiveDateTime| {
        if at.date() == now.date() {
            at.format("%H:%M").to_string()
        } else {
            at.format("%m/%d %H:%M").to_string()
        }
    };
    let mut s = format!("{} から ・ 最終確認 {}", t(p.since), t(p.observed_at));
    // 時間で外れる申告 (外出・会議) は、いつまでかを添える (今日いっぱいのものは添えない)
    if let (Some(_), Some(until)) = (p.away, p.away_until)
        && until.time() != chrono::NaiveTime::MIN
    {
        s.push_str(&format!(" ・ {} まで", t(until)));
    }
    s
}

fn banner(ui: &mut egui::Ui, fill: Color32, text: &str) {
    egui::Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).color(INK));
        });
    ui.add_space(6.0);
}

fn draw_bubble(ui: &egui::Ui, full: Rect, bird: Rect, text: &str, k: f32) {
    let width = full.width() - 16.0;
    let galley = ui.ctx().fonts(|f| {
        f.layout(
            text.to_string(),
            // 小さくしても読めるよう 11pt を下限にする
            FontId::proportional((14.0 * k).clamp(11.0, 24.0)),
            INK,
            width - 20.0,
        )
    });
    let size = galley.size() + Vec2::new(20.0, 14.0);
    let bottom = (bird.top() + 6.0).max(full.top() + size.y + 8.0);
    let rect = Rect::from_min_size(Pos2::new(full.left() + 8.0, bottom - size.y - 8.0), size);
    let p = ui.painter();
    let tail_x = (bird.center().x - 10.0).clamp(rect.left() + 14.0, rect.right() - 14.0);
    p.add(egui::Shape::convex_polygon(
        vec![
            Pos2::new(tail_x - 7.0, rect.bottom() - 1.0),
            Pos2::new(tail_x + 7.0, rect.bottom() - 1.0),
            Pos2::new(tail_x + 2.0, rect.bottom() + 9.0),
        ],
        Color32::WHITE,
        Stroke::new(1.5_f32, BLUE),
    ));
    p.rect(
        rect,
        CornerRadius::same(10),
        Color32::WHITE,
        Stroke::new(1.5_f32, BLUE),
        StrokeKind::Inside,
    );
    // 尾の付け根の線を白で消す
    p.line_segment(
        [
            Pos2::new(tail_x - 5.5, rect.bottom() - 1.0),
            Pos2::new(tail_x + 5.5, rect.bottom() - 1.0),
        ],
        Stroke::new(2.0_f32, Color32::WHITE),
    );
    p.galley(rect.min + Vec2::new(10.0, 7.0), galley, INK);
}

/// 選べる段階に丸める (settings.json や state.json に範囲外の値があっても窓が壊れないように)。
pub fn clamp_scale(pct: u32) -> u32 {
    *MASCOT_SCALES
        .iter()
        .min_by_key(|p| p.abs_diff(pct))
        .unwrap_or(&100)
}

/// その大きさのときのマスコットの窓の大きさ。
pub fn mascot_size(pct: u32) -> Vec2 {
    Vec2::new(MASCOT_SIZE[0], MASCOT_SIZE[1]) * (pct as f32 / 100.0)
}

/// 1 段大きく (`up`) / 小さく。端では止まる。
fn step_scale(pct: u32, up: bool) -> u32 {
    let i = MASCOT_SCALES
        .iter()
        .position(|p| *p == clamp_scale(pct))
        .unwrap_or(2);
    let j = if up {
        (i + 1).min(MASCOT_SCALES.len() - 1)
    } else {
        i.saturating_sub(1)
    };
    MASCOT_SCALES[j]
}

/// 窓の大きさを変えても右下の角が動かない左上の位置 (鳩は窓の右下に立っているので)。
fn anchored_min(old_min: Pos2, old_size: Vec2, new_size: Vec2) -> Pos2 {
    old_min + (old_size - new_size)
}

/// 窓の配置の診断ログ (`%LOCALAPPDATA%\HatoPo\monitor.log`)。キャラクターが見えないと言われたとき、
/// 構成と窓の位置を後から確かめるため。肥大しないよう 64KB を超えたら作り直す。
fn log_monitors(event: &str, mons: &[crate::win::Monitor], win: [i32; 4], ppp: f32) {
    use std::io::Write;
    let path = crate::boot::local_dir().join("monitor.log");
    let big = std::fs::metadata(&path).is_ok_and(|m| m.len() > 64 * 1024);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(!big)
        .write(true)
        .truncate(big)
        .open(&path);
    if let Ok(mut f) = file {
        let _ = writeln!(
            f,
            "{} {event} ppp={ppp} window={win:?} monitors={mons:?}",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
        );
    }
}

/// モニターの一覧を点の座標にする (点 = 実ピクセル / pixels_per_point)。
fn to_screens(mons: &[crate::win::Monitor], ppp: f32) -> Vec<Screen> {
    let rect = |r: [i32; 4]| {
        Rect::from_min_max(
            Pos2::new(r[0] as f32 / ppp, r[1] as f32 / ppp),
            Pos2::new(r[2] as f32 / ppp, r[3] as f32 / ppp),
        )
    };
    mons.iter()
        .map(|m| Screen {
            rect: rect(m.rect),
            work: rect(m.work),
            primary: m.primary,
        })
        .collect()
}

/// マスコットの定位置: メイン画面の右下 (タスクバーの少し上)。
fn default_position(ctx: &egui::Context, scale_pct: u32) -> [f32; 2] {
    let size = mascot_size(scale_pct);
    let screens = to_screens(&crate::win::monitors(), ctx.pixels_per_point());
    let p = match place::primary(&screens) {
        Some(s) => place::corner_position(s.work, size),
        None => {
            // モニターの情報が取れなければ、窓のあるモニターの大きさから
            let m = ctx
                .input(|i| i.viewport().monitor_size)
                .unwrap_or(Vec2::new(1366.0, 768.0));
            Pos2::new(m.x - size.x - 24.0, m.y - size.y - 64.0)
        }
    };
    [p.x, p.y]
}

/// 一覧の窓の左上と大きさ。マスコットのすぐ隣 (隠しているときは定位置の隣) に置く。
fn list_geometry(ctx: &egui::Context, hidden: bool, scale_pct: u32) -> (Pos2, Vec2) {
    let screens = to_screens(&crate::win::monitors(), ctx.pixels_per_point());
    let default_rect = || {
        let d = default_position(ctx, scale_pct);
        Rect::from_min_size(Pos2::new(d[0], d[1]), mascot_size(scale_pct))
    };
    let mascot = if hidden {
        default_rect()
    } else {
        ctx.input(|i| i.viewport().outer_rect)
            .unwrap_or_else(default_rect)
    };
    let work = place::screen_of(mascot, &screens)
        .map(|s| s.work)
        .unwrap_or_else(|| {
            let m = ctx
                .input(|i| i.viewport().monitor_size)
                .unwrap_or(Vec2::new(1366.0, 768.0));
            Rect::from_min_size(Pos2::ZERO, m)
        });
    let frame = Vec2::new(LIST_FRAME[0], LIST_FRAME[1]);
    let size = place::list_size(work, Vec2::new(LIST_SIZE[0], LIST_SIZE[1]), frame);
    (place::list_position(mascot, work, size + frame), size)
}

/// 選べるキャラクター: 鳩の巣にあるもの + 同梱の絵 + 今選んでいるもの (鳩の巣から消えていても外さない)。
fn character_choices(on_loft: &[String], chosen: Option<&str>) -> Vec<String> {
    let mut set: BTreeSet<String> = on_loft.iter().cloned().collect();
    set.insert(BUILTIN_CHARACTER.to_string());
    if let Some(c) = chosen {
        set.insert(c.to_string());
    }
    set.into_iter().collect()
}

fn about_section(ui: &mut egui::Ui, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    ui.label(RichText::new(title).size(13.0).strong().color(MUTED));
    ui.add_space(2.0);
    body(ui);
    ui.add_space(10.0);
}

pub fn window_icon() -> egui::IconData {
    let img = assets::load_tray(None, Tray::Unread);
    egui::IconData {
        rgba: img.pixels,
        width: img.width,
        height: img.height,
    }
}

/// トレイ本体と、あとで中身を変える項目 (大きさ・キャラクター)
struct TrayParts {
    tray: TrayIcon,
    scales: Vec<(u32, CheckMenuItem)>,
    characters: Submenu,
    away: Submenu,
}

fn build_tray(
    ctx: &egui::Context,
    ui_tx: Sender<UiMsg>,
    cmd_tx: Sender<Cmd>,
    imgs: &HashMap<Tray, Rgba>,
) -> Option<TrayParts> {
    let menu = Menu::new();
    let items = [
        MenuItem::with_id("open", "一覧を開く", true, None),
        MenuItem::with_id("refresh", "今すぐ確認", true, None),
        MenuItem::with_id("mascot", "マスコットの表示/非表示", true, None),
        MenuItem::with_id("about", "HatoPo について (著作権・ライセンス)", true, None),
    ];
    for i in &items {
        let _ = menu.append(i);
    }
    // 今日の居場所: 場所と内線を使っているときだけ押せる。見出しは描画のたびに今の申告へ合わせる
    let away = Submenu::new(away_menu_title(None), false);
    for (id, label) in AWAY_CHOICES {
        let _ = away.append(&MenuItem::with_id(*id, *label, true, None));
    }
    let _ = away.append(&PredefinedMenuItem::separator());
    let _ = away.append(&MenuItem::with_id(
        "away:clear",
        "申告を外す (ネットワークで判定)",
        true,
        None,
    ));
    let _ = menu.append(&away);
    // 大きさ: チェックは最初の描画 (apply_scale) で今の大きさに合わせる
    let size_menu = Submenu::new("マスコットの大きさ", true);
    let scales: Vec<(u32, CheckMenuItem)> = MASCOT_SCALES
        .iter()
        .map(|p| {
            (
                *p,
                CheckMenuItem::with_id(format!("scale-{p}"), format!("{p}%"), true, false, None),
            )
        })
        .collect();
    for (_, item) in &scales {
        let _ = size_menu.append(item);
    }
    let _ = menu.append(&size_menu);
    // キャラクター: 中身 (鳩の巣にある絵) は最初の描画で入れる
    let char_menu = Submenu::new("キャラクター", true);
    let _ = menu.append(&char_menu);
    let _ = menu.append(&PredefinedMenuItem::separator());
    // 登録状態を表示するだけ (クリック不可)。登録は鳩の巣の bat、解除は --uninstall で行う
    let registered = crate::boot::is_autostart_registered();
    let autostart = CheckMenuItem::with_id(
        "autostart",
        if registered {
            "ログオン時に自動で起動する (登録ずみ)"
        } else {
            "ログオン時に自動で起動する (未登録。鳩の巣の「自動起動を登録.bat」で登録できます)"
        },
        false,
        registered,
        None,
    );
    let _ = menu.append(&autostart);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&MenuItem::with_id("quit", "HatoPo を終了", true, None));

    let (c1, tx1) = (ctx.clone(), ui_tx.clone());
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
        let msg = match e.id.0.as_str() {
            "open" => Some(UiMsg::OpenList),
            "mascot" => Some(UiMsg::ToggleMascot),
            "about" => Some(UiMsg::OpenAbout),
            "char-default" => Some(UiMsg::SetCharacter(None)),
            "quit" => Some(UiMsg::Quit),
            "refresh" => {
                let _ = cmd_tx.send(Cmd::Refresh);
                None
            }
            id => id
                .strip_prefix("scale-")
                .and_then(|p| p.parse().ok())
                .map(UiMsg::SetScale)
                .or_else(|| {
                    id.strip_prefix("char:")
                        .map(|n| UiMsg::SetCharacter(Some(n.to_string())))
                })
                .or_else(|| away_msg(id)),
        };
        if let Some(m) = msg {
            let _ = tx1.send(m);
        }
        c1.request_repaint();
    }));
    let c2 = ctx.clone();
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = e
        {
            let _ = ui_tx.send(UiMsg::OpenList);
            c2.request_repaint();
        }
    }));

    let img = &imgs[&Tray::Inactive];
    let icon = tray_icon::Icon::from_rgba(img.pixels.clone(), img.width, img.height).ok()?;
    TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip("HatoPo")
        .with_icon(icon)
        .build()
        .ok()
        .map(|tray| TrayParts {
            tray,
            scales,
            characters: char_menu,
            away,
        })
}

/// トレイの「今日の居場所」の選択肢 (ID は `away:<種類>:<分 または day>`)。
const AWAY_CHOICES: &[(&str, &str)] = &[
    ("away:home:day", "在宅 (今日いっぱい)"),
    ("away:out:60", "外出 1 時間"),
    ("away:out:120", "外出 2 時間"),
    ("away:out:day", "外出 (今日いっぱい)"),
    ("away:meeting:30", "会議 30 分"),
    ("away:meeting:60", "会議 1 時間"),
    ("away:meeting:120", "会議 2 時間"),
    ("away:off:day", "休み (今日いっぱい)"),
];

/// トレイの項目 ID を「今日の居場所」の申告にする。
fn away_msg(id: &str) -> Option<UiMsg> {
    if id == "away:clear" {
        return Some(UiMsg::SetAway(None, None));
    }
    let mut it = id.strip_prefix("away:")?.split(':');
    let k = it.next()?;
    let kind = Away::ALL.into_iter().find(|a| a.builtin_id() == k)?;
    let minutes = match it.next()? {
        "day" => None,
        m => Some(m.parse::<i64>().ok().filter(|m| *m > 0)?),
    };
    Some(UiMsg::SetAway(Some(kind), minutes))
}

/// 「今日の居場所」の見出し。申告中なら `今日の居場所: 会議中 (11:30 まで)`。
/// ［場所と内線］の「今日の居場所」のプルダウンに出す今の申告。
fn away_combo_text(away: Option<(Away, chrono::NaiveDateTime)>) -> String {
    match away {
        None => "今日の居場所を選ぶ".into(),
        Some((a, until)) if until.time() == chrono::NaiveTime::MIN => {
            format!("{} (今日いっぱい)", a.label_ja())
        }
        Some((a, until)) => format!("{} ({} まで)", a.label_ja(), until.format("%H:%M")),
    }
}

fn away_menu_title(away: Option<(Away, chrono::NaiveDateTime)>) -> String {
    match away {
        None => "今日の居場所 (在宅・外出・会議・休み)".into(),
        Some((a, until)) if until.time() == chrono::NaiveTime::MIN => {
            format!("今日の居場所: {} (今日いっぱい)", a.label_ja())
        }
        Some((a, until)) => format!(
            "今日の居場所: {} ({} まで)",
            a.label_ja(),
            until.format("%H:%M")
        ),
    }
}

/// 日本語を表示するため Windows に入っているフォントを読む (exe を軽く保つため埋め込まない)。
fn setup_fonts(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\YuGothM.ttc",
        r"C:\Windows\Fonts\meiryo.ttc",
        r"C:\Windows\Fonts\msgothic.ttc",
    ];
    let Some(bytes) = candidates.iter().find_map(|p| std::fs::read(p).ok()) else {
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "jp".into(),
        std::sync::Arc::new(egui::FontData::from_owned(bytes)),
    );
    for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts
            .families
            .entry(fam)
            .or_default()
            .insert(0, "jp".into());
    }
    ctx.set_fonts(fonts);
}

fn setup_style(ctx: &egui::Context) {
    ctx.set_visuals(egui::Visuals::light());
    ctx.style_mut(|s| {
        s.spacing.item_spacing = Vec2::new(8.0, 6.0);
        s.spacing.button_padding = Vec2::new(10.0, 5.0);
        for f in s.text_styles.values_mut() {
            f.size = f.size.max(13.0);
        }
    });
}

/// 文字とプルダウン・ボタンを 1 行に並べ、縦の中央でそろえる。
/// egui の横並びは最初の行の高さを `interact_size.y` で決め、後から高い部品が来ても先に置いた文字は動かない。
/// その高さを行の間だけ部品に合わせて広げる。
fn aligned_row<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = ROW_CONTROL_HEIGHT;
        ui.horizontal(add).inner
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::{
        AWAY_CHOICES, Extension, Pos2, UiMsg, Vec2, anchored_min, away_combo_text, away_menu_title,
        away_msg, character_choices, clamp_scale, filter_board, link_label, mascot_size,
        my_location, sender_label, step_scale, when_text,
    };
    use hatopo_core::{Away, Board, Directory, Member, Origin, Person};

    #[test]
    fn when_text_shows_since_and_last_check_with_dates_only_when_needed() {
        let at = |d: u32, h: u32, m: u32| {
            chrono::NaiveDate::from_ymd_opt(2026, 12, d)
                .unwrap()
                .and_hms_opt(h, m, 0)
                .unwrap()
        };
        let p = |since, seen, stale| Person {
            user: "taro".into(),
            name: "taro".into(),
            host: "pc-1".into(),
            since,
            observed_at: seen,
            stale,
            phone: String::new(),
            away: None,
            away_until: None,
        };
        assert_eq!(
            when_text(&p(at(12, 9, 12), at(12, 9, 45), false), at(12, 9, 50)),
            "09:12 から ・ 最終確認 09:45"
        );
        assert_eq!(
            when_text(&p(at(11, 8, 0), at(11, 17, 30), true), at(12, 9, 50)),
            "12/11 08:00 から ・ 最終確認 12/11 17:30",
            "古い人も注意書きは付けない (灰色で分かる)"
        );
    }

    #[test]
    fn when_text_adds_until_for_timed_declarations_only() {
        let at = |h: u32, m: u32| {
            chrono::NaiveDate::from_ymd_opt(2026, 12, 12)
                .unwrap()
                .and_hms_opt(h, m, 0)
                .unwrap()
        };
        let mut p = Person {
            user: "taro".into(),
            name: "taro".into(),
            host: "pc-1".into(),
            phone: String::new(),
            since: at(9, 0),
            observed_at: at(9, 30),
            stale: false,
            away: Some(Away::Meeting),
            away_until: Some(at(11, 30)),
        };
        assert_eq!(
            when_text(&p, at(9, 40)),
            "09:00 から ・ 最終確認 09:30 ・ 11:30 まで"
        );
        p.away = Some(Away::Home);
        p.away_until = Some(at(0, 0) + chrono::Duration::days(1));
        assert_eq!(when_text(&p, at(9, 40)), "09:00 から ・ 最終確認 09:30");
    }

    #[test]
    fn filter_board_matches_places_whole_and_people_individually() {
        use hatopo_core::{Card, Location};
        let t = chrono::NaiveDate::from_ymd_opt(2026, 12, 12)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap();
        let person = |user: &str, name: &str, phone: &str| Person {
            user: user.into(),
            name: name.into(),
            host: "pc".into(),
            phone: phone.into(),
            since: t,
            observed_at: t,
            stale: false,
            away: None,
            away_until: None,
        };
        let card = |name: &str, ext: &str, people: Vec<Person>| Card {
            location: Location {
                id: name.into(),
                name: name.into(),
                extensions: vec![Extension {
                    number: ext.into(),
                    label: String::new(),
                }],
                ..Default::default()
            },
            people,
        };
        let b = Board {
            cards: vec![
                card(
                    "本館 2F",
                    "201",
                    vec![
                        person("taro", "山田 太郎", ""),
                        person("hanako", "佐藤 花子", ""),
                    ],
                ),
                card("倉庫", "401", vec![]),
            ],
            unknown: vec![person("Shiro", "shiro", "PHS 9999")],
        };
        assert_eq!(filter_board(&b, "  "), b);
        let r = filter_board(&b, "花子");
        assert_eq!(r.cards.len(), 1);
        assert_eq!(r.cards[0].people.len(), 1, "当たった人だけ");
        assert!(r.unknown.is_empty());
        let r = filter_board(&b, "本館");
        assert_eq!(r.cards[0].people.len(), 2, "場所に当たれば全員");
        assert_eq!(filter_board(&b, "401").cards[0].location.name, "倉庫");
        assert_eq!(filter_board(&b, "SHIRO").unknown.len(), 1);
        assert_eq!(
            filter_board(&b, "9999").unknown.len(),
            1,
            "連絡先でも探せる"
        );
        let none = filter_board(&b, "存在しない");
        assert!(none.cards.is_empty() && none.unknown.is_empty());
    }

    #[test]
    fn away_menu_ids_parse_and_title_shows_state() {
        assert_eq!(
            away_msg("away:meeting:60"),
            Some(UiMsg::SetAway(Some(Away::Meeting), Some(60)))
        );
        assert_eq!(
            away_msg("away:home:day"),
            Some(UiMsg::SetAway(Some(Away::Home), None))
        );
        assert_eq!(away_msg("away:clear"), Some(UiMsg::SetAway(None, None)));
        assert_eq!(away_msg("away:nap:60"), None);
        assert_eq!(away_msg("away:out:-5"), None);
        assert_eq!(away_msg("scale-100"), None);
        for (id, _) in AWAY_CHOICES {
            assert!(away_msg(id).is_some(), "{id}");
        }
        let d = chrono::NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        assert_eq!(
            away_menu_title(Some((Away::Meeting, d.and_hms_opt(11, 30, 0).unwrap()))),
            "今日の居場所: 会議中 (11:30 まで)"
        );
        assert_eq!(
            away_menu_title(Some((
                Away::Home,
                d.succ_opt().unwrap().and_hms_opt(0, 0, 0).unwrap()
            ))),
            "今日の居場所: 在宅 (今日いっぱい)"
        );
    }

    /// v0.11.0 Ken 依頼: ［場所と内線］の右上のプルダウンにも今の申告を出す
    #[test]
    fn away_combo_shows_current_declaration_or_prompt() {
        let d = chrono::NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        assert_eq!(away_combo_text(None), "今日の居場所を選ぶ");
        assert_eq!(
            away_combo_text(Some((Away::Out, d.and_hms_opt(14, 5, 0).unwrap()))),
            "外出中 (14:05 まで)"
        );
        assert_eq!(
            away_combo_text(Some((
                Away::Off,
                d.succ_opt().unwrap().and_hms_opt(0, 0, 0).unwrap()
            ))),
            "休み (今日いっぱい)"
        );
    }

    #[test]
    fn my_location_finds_my_card_ignoring_case() {
        use hatopo_core::{Card, Location};
        let t = chrono::NaiveDate::from_ymd_opt(2026, 12, 12)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap();
        let person = |u: &str| Person {
            user: u.into(),
            name: u.into(),
            host: "pc-1".into(),
            since: t,
            observed_at: t,
            stale: false,
            phone: String::new(),
            away: None,
            away_until: None,
        };
        let card = |name: &str, people| Card {
            location: Location {
                id: name.into(),
                name: name.into(),
                ..Default::default()
            },
            people,
        };
        let b = Board {
            cards: vec![
                card("1F", vec![person("jiro")]),
                card("2F", vec![person("Taro")]),
            ],
            unknown: vec![person("saburo")],
        };
        assert_eq!(my_location(&b, "taro"), Some("2F"));
        assert_eq!(my_location(&b, "saburo"), None, "場所不明は None");
    }

    #[test]
    fn sender_shows_directory_names_first_and_falls_back_to_ids() {
        let by = Origin {
            user: "taro".into(),
            host: "pc-0123".into(),
        };
        let m = |id: &str, name: &str| Member {
            id: id.into(),
            name: name.into(),
            ..Default::default()
        };
        let full = Directory {
            users: vec![m("taro", "山田 太郎")],
            devices: vec![m("pc-0123", "組立 2 班")],
            ..Default::default()
        };
        assert_eq!(
            sender_label(&by, &full),
            "山田 太郎 (taro) ・ 組立 2 班 (pc-0123)"
        );
        let user_only = Directory {
            users: vec![m("taro", "山田 太郎")],
            devices: vec![m("pc-0123", "")],
            ..Default::default()
        };
        assert_eq!(sender_label(&by, &user_only), "山田 太郎 (taro) ・ pc-0123");
        assert_eq!(
            sender_label(&by, &Directory::default()),
            "taro (pc-0123)",
            "名簿が無ければ今までと同じ"
        );
    }

    #[test]
    fn scale_steps_and_clamps() {
        assert_eq!(step_scale(100, true), 125);
        assert_eq!(step_scale(100, false), 75);
        assert_eq!(step_scale(200, true), 200, "上の端で止まる");
        assert_eq!(step_scale(50, false), 50, "下の端で止まる");
        assert_eq!(clamp_scale(110), 100);
        assert_eq!(clamp_scale(999), 200);
        assert_eq!(clamp_scale(0), 50);
        assert_eq!(mascot_size(200), Vec2::new(440.0, 420.0));
    }

    #[test]
    fn resizing_keeps_bottom_right_corner() {
        let old_min = Pos2::new(1000.0, 800.0);
        let old = mascot_size(100);
        let new = mascot_size(150);
        let m = anchored_min(old_min, old, new);
        assert_eq!(m + new, old_min + old);
    }

    #[test]
    fn character_choices_always_include_builtin_and_current_pick() {
        assert_eq!(character_choices(&[], None), ["HatoPoBlue"]);
        let on_loft = ["HatoPoPink".to_string(), "HatoPoBlue".to_string()];
        assert_eq!(
            character_choices(&on_loft, Some("HatoPoGreen")),
            ["HatoPoBlue", "HatoPoGreen", "HatoPoPink"],
            "鳩の巣から消えた絵を選んでいても一覧から外さない"
        );
    }

    #[test]
    fn link_labels_are_short_and_readable() {
        assert_eq!(link_label(r"\\server\共有\工数表.xlsm"), "工数表.xlsm");
        assert_eq!(link_label(r"C:\tools\更新\"), "更新");
        assert_eq!(link_label("https://example.com/a"), "https://example.com/a");
        assert_eq!(link_label("notes.txt"), "notes.txt");
    }
}

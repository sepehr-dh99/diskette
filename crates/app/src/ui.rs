//! The Diskette window: Overview, Owners, Explorer and Cleanup screens.

use crate::model::{ActionJob, Analysis, RefreshJob, RunningScan, Scope};
use crate::theme::{FONT, Theme};
use diskette_actions::DeleteService;
use diskette_core::format::{bytes, count, duration, signed_bytes};
use diskette_core::treemap::{Rect, squarify};
use diskette_core::{NodeId, ROOT, flags};
use diskette_owners::{ActionSpec, OwnerId, Risk, owner_def, owner_id};
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, ElementId, FocusHandle, Focusable, Rgba,
    SharedString, Stateful, Task, Window, WindowAppearance, actions, div, pattern_slash,
    prelude::*, px, relative, rgba,
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

actions!(
    diskette,
    [
        ShowOverview,
        ShowOwners,
        ShowExplorer,
        ShowCleanup,
        ScanDisk,
        ScanHome,
        Rescan,
        StopScan,
        ToggleTheme,
        GoUp,
        CloseSheet,
        Quit,
        TrashSelected,
        RevealSelected,
    ]
);

const BODY: f32 = 11.0;
const BIG: f32 = 22.0;
const LIST_LIMIT: usize = 250;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Screen {
    Overview,
    Owners,
    Explorer,
    Cleanup,
}

enum Sheet {
    ConfirmTrash {
        title: String,
        paths: Vec<PathBuf>,
        bytes: u64,
    },
    ConfirmCleanup {
        picks: Vec<usize>,
        bytes: u64,
    },
    ConfirmEmptyTrash {
        bytes: u64,
    },
    Working {
        title: String,
        job: ActionJob,
        /// Suggestions being carried out; removed from the list when done.
        picks: Vec<usize>,
    },
    Report {
        title: String,
        headline: String,
        lines: Vec<String>,
        /// Offer to open the Trash (after something was moved there).
        trash: bool,
    },
}

pub struct DisketteView {
    focus: FocusHandle,
    theme: Theme,
    screen: Screen,
    scope: Scope,
    home: PathBuf,
    running: Option<RunningScan>,
    analysis: Option<Analysis>,
    poll: Option<Task<()>>,
    dir: NodeId,
    selected: Option<NodeId>,
    owner_sel: Option<OwnerId>,
    checked: HashSet<usize>,
    sheet: Option<Sheet>,
    delete: Arc<DeleteService>,
    full_disk_access: Option<bool>,
    /// Rank of each owner id in the current scan (usize::MAX if absent).
    ranks: Vec<usize>,
    /// Waiting for the user to grant Full Disk Access before the first scan.
    awaiting_access: bool,
    ticks: u64,
    /// Updating the analysis in place after a cleanup.
    refresh: Option<RefreshJob>,
    /// Treemap tile under the pointer, shown in the info bar.
    hovered: Option<NodeId>,
}

impl Focusable for DisketteView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

// ---------------------------------------------------------------- helpers

fn text(t: &Theme, s: impl Into<SharedString>) -> Div {
    div().text_color(t.ink).child(s.into())
}

fn dim(t: &Theme, s: impl Into<SharedString>) -> Div {
    div().text_color(t.dim).child(s.into())
}

fn heading(t: &Theme, s: impl Into<SharedString>) -> Div {
    div().text_size(px(BIG)).text_color(t.ink).child(s.into())
}

fn panel(t: &Theme) -> Div {
    div()
        .bg(t.panel)
        .border_1()
        .border_b_2()
        .border_r_2()
        .border_color(t.border)
        .p_3()
}

fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    t: Theme,
    primary: bool,
) -> Stateful<Div> {
    let (bg, fg) = if primary {
        (t.accent, t.on_accent)
    } else {
        (t.panel, t.ink)
    };
    div()
        .id(id)
        .flex_none()
        .px_3()
        .py_1()
        .bg(bg)
        .text_color(fg)
        .border_1()
        .border_b_2()
        .border_r_2()
        .border_color(t.border)
        .cursor_pointer()
        .hover(move |s| s.bg(t.accent).text_color(t.on_accent))
        .child(label.into())
}

fn bar(t: &Theme, frac: f64, color: Rgba) -> Div {
    div()
        .h(px(10.))
        .w_full()
        .flex_none()
        .border_1()
        .border_color(t.border)
        .bg(t.bg)
        .child(
            div()
                .h_full()
                .w(relative(frac.clamp(0.0, 1.0) as f32))
                .bg(color),
        )
}

fn badge(label: &'static str, color: Rgba) -> Div {
    div()
        .flex_none()
        .px_1()
        .border_1()
        .border_color(color)
        .text_color(color)
        .child(label)
}

fn risk_color(t: &Theme, r: Risk) -> Rgba {
    match r {
        Risk::Safe => t.owners[2],
        Risk::Rebuildable => t.accent,
        Risk::Review => t.owners[1],
        Risk::Personal => t.dim,
    }
}

/// Colour for an owner: by its rank in the current scan, so the biggest
/// owners get distinct hues. Unattributed space is grey.
fn owner_color(t: &Theme, ranks: &[usize], id: OwnerId) -> Rgba {
    match ranks.get(id as usize).copied() {
        Some(r) if r != usize::MAX && id != diskette_owners::UNATTRIBUTED => t.owners[r % 5],
        _ => t.owners[5],
    }
}

fn short_path(path: &str, home: &str) -> String {
    match path.strip_prefix(home) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_string(),
    }
}

// ---------------------------------------------------------------- state

impl DisketteView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let theme = match window.appearance() {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Theme::graphite(),
            _ => Theme::platinum(),
        };
        let home = diskette_platform::home_dir();
        let delete = Arc::new(DeleteService::new(
            &home,
            DeleteService::default_log_path(&home),
            diskette_platform::trasher(),
        ));
        let mut view = DisketteView {
            focus,
            theme,
            screen: Screen::Overview,
            scope: Scope::Disk,
            full_disk_access: diskette_platform::has_full_disk_access(&home),
            home,
            running: None,
            analysis: None,
            poll: None,
            dir: ROOT,
            selected: None,
            owner_sel: None,
            checked: HashSet::new(),
            sheet: None,
            delete,
            ranks: Vec::new(),
            awaiting_access: false,
            ticks: 0,
            refresh: None,
            hovered: None,
        };
        if view.full_disk_access == Some(false) {
            // Ask once for Full Disk Access instead of letting macOS prompt
            // for every protected folder during the scan.
            view.awaiting_access = true;
            view.ensure_polling(cx);
        } else {
            view.start_scan(Scope::Disk, cx);
        }
        view
    }

    fn home_shown(&self) -> String {
        diskette_core::display_path(&self.home)
    }

    fn start_scan(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        self.scope = scope;
        self.awaiting_access = false;
        self.full_disk_access = diskette_platform::has_full_disk_access(&self.home);
        let skip = if self.full_disk_access == Some(false) {
            diskette_platform::protected_folders(&self.home)
        } else {
            Vec::new()
        };
        self.running = Some(RunningScan::start(scope, self.home.clone(), skip));
        if self.analysis.is_none() {
            self.screen = Screen::Overview;
        }
        self.ensure_polling(cx);
        cx.notify();
    }

    fn ensure_polling(&mut self, cx: &mut Context<Self>) {
        if self.poll.is_some() {
            return;
        }
        self.poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let busy = this
                    .update(cx, |view, cx| {
                        let busy = view.tick(cx);
                        cx.notify();
                        busy
                    })
                    .unwrap_or(false);
                if !busy {
                    break;
                }
            }
            let _ = this.update(cx, |view, cx| {
                view.poll = None;
                if view.needs_poll() {
                    view.ensure_polling(cx);
                }
            });
        }));
    }

    fn needs_poll(&self) -> bool {
        self.running.is_some()
            || self.refresh.is_some()
            || self.awaiting_access
            || matches!(self.sheet, Some(Sheet::Working { .. }))
    }

    /// Picks up finished background work. Returns true while work remains.
    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        self.ticks += 1;
        let mut busy = false;
        if self.awaiting_access {
            if self.ticks % 15 == 0
                && diskette_platform::has_full_disk_access(&self.home) != Some(false)
            {
                self.full_disk_access = Some(true);
                self.start_scan(Scope::Disk, cx);
            }
            busy = true;
        }
        if let Some(r) = &self.running {
            let finished = r.result.lock().unwrap().take();
            match finished {
                Some(a) => {
                    self.running = None;
                    // Stay in the folder the user was looking at.
                    let keep = self.analysis.as_ref().map(|old| old.tree.path(self.dir));
                    self.set_analysis(a);
                    if let Some(id) = keep.and_then(|p| self.analysis.as_ref()?.tree.find(&p)) {
                        self.dir = id;
                    }
                }
                None => busy = true,
            }
        }
        if let Some(job) = &self.refresh {
            let finished = job.done.lock().unwrap().take();
            match finished {
                Some(a) => {
                    self.refresh = None;
                    self.apply_refresh(a);
                }
                None => busy = true,
            }
        }
        let report = match &self.sheet {
            Some(Sheet::Working { title, job, picks }) => match job.done.lock().unwrap().take() {
                Some(r) => Some((title.clone(), r, picks.clone())),
                None => {
                    busy = true;
                    None
                }
            },
            _ => None,
        };
        if let Some((title, r, mut picks)) = report {
            // Folders that tool commands cleaned get measured again.
            let mut rescan: Vec<PathBuf> = Vec::new();
            if let Some(a) = self.analysis.as_ref() {
                for &i in &picks {
                    if let Some(s) = a.suggestions.get(i)
                        && matches!(s.action, ActionSpec::Command { .. })
                    {
                        rescan.extend(a.attribution.items(s.owner).iter().map(|n| a.tree.path(*n)));
                    }
                }
            }
            // Done items leave the list so they can't be run twice.
            if let Some(a) = self.analysis.as_mut() {
                picks.sort_unstable();
                picks.dedup();
                for i in picks.into_iter().rev() {
                    if i < a.suggestions.len() {
                        a.suggestions.remove(i);
                    }
                }
            }
            self.checked.clear();
            let title = if r.had_problems {
                format!("{title}: SOME STEPS FAILED")
            } else {
                title
            };
            self.sheet = Some(Sheet::Report {
                title,
                headline: r.headline,
                lines: r.lines,
                trash: true,
            });
            // Update the numbers in place: cut out what was deleted and
            // re-measure only the folders that changed, instead of a full rescan.
            if let Some(a) = self.analysis.clone() {
                if !r.moved_paths.is_empty() || r.ran_commands {
                    rescan.push(self.delete.trash_dir());
                }
                self.refresh = Some(RefreshJob::start(
                    a,
                    r.moved_paths,
                    rescan,
                    r.ran_commands,
                    self.home.clone(),
                ));
            }
            let _ = cx;
            busy = true;
        }
        busy
    }

    /// Takes an analysis updated in place, keeping the user where they were.
    fn apply_refresh(&mut self, a: Analysis) {
        if !a.tree.is_attached(self.dir) {
            self.dir = ROOT;
        }
        if self.selected.is_some_and(|s| !a.tree.is_attached(s)) {
            self.selected = None;
        }
        self.hovered = None;
        let (dir, selected, owner) = (self.dir, self.selected, self.owner_sel);
        self.set_analysis(a);
        self.dir = dir;
        self.selected = selected;
        if owner.is_some_and(|o| {
            self.analysis
                .as_ref()
                .is_some_and(|a| a.attribution.total(o) > 0)
        }) {
            self.owner_sel = owner;
        }
    }

    fn set_analysis(&mut self, a: Analysis) {
        self.hovered = None;
        self.checked = a
            .suggestions
            .iter()
            .enumerate()
            .filter(|(_, s)| s.checked_by_default && s.is_actionable())
            .map(|(i, _)| i)
            .collect();
        self.dir = ROOT;
        self.selected = None;
        let ranked = a.attribution.ranked();
        self.ranks = vec![usize::MAX; a.attribution.totals.len()];
        for (i, id) in ranked.iter().enumerate() {
            self.ranks[*id as usize] = i;
        }
        self.owner_sel = ranked.first().copied();
        self.analysis = Some(a);
    }

    fn run_steps(
        &mut self,
        title: String,
        steps: Vec<(String, ActionSpec)>,
        picks: Vec<usize>,
        cx: &mut Context<Self>,
    ) {
        let job = ActionJob::start(steps, self.delete.clone());
        self.sheet = Some(Sheet::Working { title, job, picks });
        self.ensure_polling(cx);
        cx.notify();
    }

    fn ask_empty_trash(&mut self) {
        let bytes = self
            .analysis
            .as_ref()
            .and_then(|a| owner_id("trash").map(|o| a.attribution.total(o)))
            .unwrap_or(0);
        self.sheet = Some(Sheet::ConfirmEmptyTrash { bytes });
    }

    fn open_in_explorer(&mut self, id: NodeId) {
        let Some(a) = &self.analysis else { return };
        let node = a.tree.node(id);
        if node.is_dir() {
            self.dir = id;
            self.selected = None;
        } else {
            self.dir = a.tree.parent(id).unwrap_or(ROOT);
            self.selected = Some(id);
        }
        self.screen = Screen::Explorer;
    }

    fn ask_trash(&mut self, id: NodeId) {
        let Some(a) = &self.analysis else { return };
        let path = a.tree.path(id);
        let shown = a.tree.display_path(id);
        match self.delete.check(&path) {
            Ok(_) => {
                self.sheet = Some(Sheet::ConfirmTrash {
                    title: short_path(&shown, &self.home_shown()),
                    bytes: a.tree.node(id).alloc,
                    paths: vec![path],
                })
            }
            Err(why) => {
                self.sheet = Some(Sheet::Report {
                    title: "Can't move this to the Trash".into(),
                    headline: format!("{shown} {why}."),
                    lines: Vec::new(),
                    trash: false,
                })
            }
        }
    }

    // ------------------------------------------------------------ actions

    fn act_overview(&mut self, _: &ShowOverview, _: &mut Window, cx: &mut Context<Self>) {
        self.screen = Screen::Overview;
        cx.notify();
    }
    fn act_owners(&mut self, _: &ShowOwners, _: &mut Window, cx: &mut Context<Self>) {
        self.screen = Screen::Owners;
        cx.notify();
    }
    fn act_explorer(&mut self, _: &ShowExplorer, _: &mut Window, cx: &mut Context<Self>) {
        self.screen = Screen::Explorer;
        cx.notify();
    }
    fn act_cleanup(&mut self, _: &ShowCleanup, _: &mut Window, cx: &mut Context<Self>) {
        self.screen = Screen::Cleanup;
        cx.notify();
    }
    fn act_scan_disk(&mut self, _: &ScanDisk, _: &mut Window, cx: &mut Context<Self>) {
        self.start_scan(Scope::Disk, cx);
    }
    fn act_scan_home(&mut self, _: &ScanHome, _: &mut Window, cx: &mut Context<Self>) {
        self.start_scan(Scope::Home, cx);
    }
    fn act_rescan(&mut self, _: &Rescan, _: &mut Window, cx: &mut Context<Self>) {
        let scope = self.scope;
        self.start_scan(scope, cx);
    }
    fn act_stop(&mut self, _: &StopScan, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(r) = &self.running {
            r.progress.cancel();
        }
        cx.notify();
    }
    fn act_theme(&mut self, _: &ToggleTheme, _: &mut Window, cx: &mut Context<Self>) {
        self.theme = self.theme.toggled();
        cx.notify();
    }
    fn act_up(&mut self, _: &GoUp, _: &mut Window, cx: &mut Context<Self>) {
        if self.screen == Screen::Explorer {
            if let Some(p) = self.analysis.as_ref().and_then(|a| a.tree.parent(self.dir)) {
                self.dir = p;
                self.selected = None;
                cx.notify();
            }
        }
    }
    fn act_close_sheet(&mut self, _: &CloseSheet, _: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.sheet, Some(Sheet::Working { .. })) {
            self.sheet = None;
            cx.notify();
        }
    }
    fn act_trash(&mut self, _: &TrashSelected, _: &mut Window, cx: &mut Context<Self>) {
        if self.screen == Screen::Explorer {
            if let Some(id) = self.selected {
                self.ask_trash(id);
                cx.notify();
            }
        }
    }
    fn act_reveal(&mut self, _: &RevealSelected, _: &mut Window, cx: &mut Context<Self>) {
        if let (Some(a), Some(id)) = (&self.analysis, self.selected) {
            cx.reveal_path(&a.tree.path(id));
        }
    }

    // ------------------------------------------------------------ chrome

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let scanning = self.running.is_some();
        let scope_btn = |id: &'static str, scope: Scope| {
            let active = self.scope == scope;
            button(id, scope.label(), t, active).on_click(cx.listener(
                move |v, _: &ClickEvent, _, cx| {
                    v.start_scan(scope, cx);
                },
            ))
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_4()
            .py_2()
            .bg(t.panel)
            .border_b_2()
            .border_color(t.border)
            .child(logo(&t))
            .child(div().text_size(px(BIG)).child("DISKETTE"))
            .child(div().flex_1())
            .child(dim(&t, "SCAN:"))
            .child(scope_btn("scope-disk", Scope::Disk))
            .child(scope_btn("scope-home", Scope::Home))
            .child(if scanning {
                button("stop", "STOP  CMD-.", t, true)
                    .on_click(cx.listener(|v, _: &ClickEvent, w, cx| v.act_stop(&StopScan, w, cx)))
            } else {
                button("rescan", "RESCAN  CMD-R", t, true)
                    .on_click(cx.listener(|v, _: &ClickEvent, w, cx| v.act_rescan(&Rescan, w, cx)))
            })
            .child(
                button("theme", t.name(), t, false).on_click(
                    cx.listener(|v, _: &ClickEvent, w, cx| v.act_theme(&ToggleTheme, w, cx)),
                ),
            )
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let item = |id: &'static str, label: &'static str, screen: Screen| {
            let active = self.screen == screen;
            div()
                .id(id)
                .px_3()
                .py_2()
                .cursor_pointer()
                .border_b_1()
                .border_color(t.border)
                .when(active, |d| d.bg(t.accent).text_color(t.on_accent))
                .when(!active, |d| d.hover(move |s| s.bg(t.bg)))
                .child(label)
                .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                    v.screen = screen;
                    cx.notify();
                }))
        };
        let mut side = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(190.))
            .h_full()
            .bg(t.panel)
            .border_r_2()
            .border_color(t.border)
            .child(item("nav-1", "1  OVERVIEW", Screen::Overview))
            .child(item("nav-2", "2  OWNERS", Screen::Owners))
            .child(item("nav-3", "3  EXPLORER", Screen::Explorer))
            .child(item("nav-4", "4  CLEANUP", Screen::Cleanup))
            .child(div().flex_1());
        if let Some(rc) = self.analysis.as_ref().and_then(|a| a.recon.as_ref()) {
            let used = rc.container_used as f64 / rc.capacity.max(1) as f64;
            side = side.child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(dim(&t, "FREE SPACE"))
                    .child(text(&t, bytes(rc.available)))
                    .child(bar(&t, used, t.accent))
                    .child(dim(&t, format!("of {}", bytes(rc.capacity)))),
            );
        }
        if self.full_disk_access == Some(false) {
            side = side.child(
                div()
                    .m_2()
                    .p_2()
                    .border_1()
                    .border_color(t.danger)
                    .text_color(t.danger)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child("LIMITED SCAN: NO FULL DISK ACCESS")
                    .child(button("fda-side", "GRANT", t, false).on_click(
                        |_: &ClickEvent, _, cx: &mut App| {
                            cx.open_url(diskette_platform::FULL_DISK_ACCESS_URL)
                        },
                    )),
            );
        }
        side
    }

    fn status_bar(&self) -> impl IntoElement {
        let t = self.theme;
        let left = if let Some(r) = &self.running {
            let p = &r.progress;
            format!(
                "SCANNING {}  ·  {} files  ·  {} folders  ·  {}  ·  {}",
                r.scope.label(),
                count(p.files.load(std::sync::atomic::Ordering::Relaxed)),
                count(p.dirs.load(std::sync::atomic::Ordering::Relaxed)),
                bytes(p.alloc.load(std::sync::atomic::Ordering::Relaxed)),
                duration(r.started.elapsed()),
            )
        } else if let Some(a) = &self.analysis {
            format!(
                "{}{}  ·  {} files  ·  {} folders  ·  {}  in {}",
                a.scope.label(),
                if a.cancelled { " (STOPPED EARLY)" } else { "" },
                count(a.stats.files),
                count(a.stats.dirs),
                bytes(a.stats.alloc),
                duration(a.stats.elapsed),
            )
        } else {
            "READY".to_string()
        };
        let left = if self.refresh.is_some() {
            format!("UPDATING…  ·  {left}")
        } else {
            left
        };
        div()
            .flex()
            .flex_none()
            .px_3()
            .py_1()
            .bg(t.panel)
            .border_t_2()
            .border_color(t.border)
            .text_color(t.dim)
            .child(left)
            .child(div().flex_1())
            .child("CMD-1..4 SCREENS  ·  CMD-T THEME")
    }

    // ------------------------------------------------------------ overview

    fn overview(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        if let Some(r) = &self.running {
            return self.progress_view(r);
        }
        if self.awaiting_access {
            return self.access_view(cx);
        }
        let Some(a) = &self.analysis else {
            return panel(&t)
                .child(text(&t, "No scan yet. Press RESCAN."))
                .into_any_element();
        };
        let mut col = div().flex().flex_col().gap_4();

        if let Some(rc) = &a.recon {
            let cap = rc.capacity.max(1) as f64;
            let ranked = a.attribution.ranked();
            let top: Vec<OwnerId> = ranked.iter().copied().take(7).collect();
            let rest: u64 = ranked
                .iter()
                .skip(7)
                .map(|id| a.attribution.total(*id))
                .sum();
            let mut segs: Vec<(String, u64, gpui::Fill)> = top
                .iter()
                .map(|id| {
                    (
                        owner_def(*id).name.to_string(),
                        a.attribution.total(*id),
                        owner_color(&t, &self.ranks, *id).into(),
                    )
                })
                .collect();
            segs.push(("Other owners".into(), rest, t.dim.into()));
            segs.push((
                "Shared by clones".into(),
                rc.clone_shared,
                pattern_slash(t.dim, 1.0, 3.0).into(),
            ));
            segs.push((
                "System and other volumes".into(),
                rc.other_volumes,
                pattern_slash(t.ink, 1.0, 4.0).into(),
            ));
            segs.push((
                "Not seen in files".into(),
                rc.residual.max(0) as u64,
                pattern_slash(t.danger, 1.0, 4.0).into(),
            ));
            let mut cap_bar = div()
                .flex()
                .w_full()
                .h(px(36.))
                .border_2()
                .border_color(t.border)
                .bg(t.panel);
            let mut legend = div().flex().flex_wrap().gap_x_4().gap_y_1();
            for (name, b, fill) in segs.into_iter().filter(|s| s.1 > 0) {
                cap_bar = cap_bar.child(
                    div()
                        .h_full()
                        .flex_none()
                        .w(relative((b as f64 / cap) as f32))
                        .bg(fill.clone())
                        .border_r_1()
                        .border_color(t.border),
                );
                legend = legend.child(
                    div()
                        .flex()
                        .gap_1()
                        .items_center()
                        .child(
                            div()
                                .size(px(11.))
                                .border_1()
                                .border_color(t.border)
                                .bg(fill),
                        )
                        .child(text(&t, name))
                        .child(dim(&t, bytes(b))),
                );
            }
            legend = legend.child(
                div()
                    .flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .size(px(11.))
                            .border_1()
                            .border_color(t.border)
                            .bg(t.panel),
                    )
                    .child(text(&t, "Free"))
                    .child(dim(&t, bytes(rc.available))),
            );
            col = col.child(
                panel(&t)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .child(heading(&t, format!("{} USED", bytes(rc.container_used))))
                            .child(div().flex_1())
                            .child(dim(&t, format!("{} free of {}", bytes(rc.available), bytes(rc.capacity)))),
                    )
                    .child(cap_bar)
                    .child(legend)
                    .child(dim(
                        &t,
                        format!(
                            "= files {}  + shared clones {}  + system & other volumes {}  + not seen in files {}   [{}]",
                            bytes(rc.scanned),
                            bytes(rc.clone_shared),
                            bytes(rc.other_volumes),
                            signed_bytes(rc.residual),
                            if rc.adds_up() { "adds up" } else { "mismatch" }
                        ),
                    )),
            );
            if rc.residual_share() > 0.05 {
                let mut lines = vec![format!(
                    "{} of used space is not in any file the scan could read.",
                    bytes(rc.residual.max(0) as u64)
                )];
                if !a.snapshots.is_empty() {
                    lines.push(format!(
                        "{} local Time Machine snapshots hold deleted files until macOS thins them (newest {}).",
                        a.snapshots.len(),
                        a.snapshots.last().cloned().unwrap_or_default()
                    ));
                }
                if a.stats.locked_count > 0 {
                    lines.push(if self.full_disk_access == Some(false) {
                        format!(
                            "{} protected folders were not read (no Full Disk Access).",
                            count(a.stats.locked_count)
                        )
                    } else {
                        format!(
                            "{} system folders are closed to every app by macOS (System Integrity Protection).",
                            count(a.stats.locked_count)
                        )
                    });
                }
                col = col.child(notice(&t, "WHERE IS THE REST?", lines));
            }
        } else {
            col = col.child(
                panel(&t)
                    .child(heading(
                        &t,
                        format!("{} IN YOUR HOME FOLDER", bytes(a.stats.alloc)),
                    ))
                    .child(dim(
                        &t,
                        short_path(&a.tree.display_path(ROOT), &self.home_shown()),
                    )),
            );
        }

        if a.stats.locked_count > 0 && self.full_disk_access == Some(false) {
            col = col.child(
                panel(&t)
                    .flex()
                    .items_center()
                    .gap_3()
                    .border_color(t.danger)
                    .child(
                        text(
                            &t,
                            format!(
                                "{} protected folders were not read.",
                                count(a.stats.locked_count)
                            ),
                        )
                        .text_color(t.danger),
                    )
                    .child(dim(
                        &t,
                        "Grant Full Disk Access to measure them, then rescan.",
                    ))
                    .child(div().flex_1())
                    .child(button("fda", "OPEN SETTINGS", t, false).on_click(
                        |_: &ClickEvent, _, cx: &mut App| {
                            cx.open_url(diskette_platform::FULL_DISK_ACCESS_URL)
                        },
                    )),
            );
        }

        if let Some(d) = &a.docker.vm_disk {
            let mut lines = vec![format!(
                "Docker.raw takes {} on disk (its maximum size is {}).",
                bytes(d.alloc),
                bytes(d.logical)
            )];
            if a.docker.running {
                lines.push(format!(
                    "Inside it: {} used by images, containers, volumes and build cache; {} reclaimable.",
                    bytes(a.docker.used_inside()),
                    bytes(a.docker.reclaimable())
                ));
                if a.docker.vm_slack() > 500_000_000 {
                    lines.push(format!(
                        "{} was freed inside Docker but not returned to macOS yet.",
                        bytes(a.docker.vm_slack())
                    ));
                }
            } else {
                lines.push("Start Docker to see what is inside.".into());
            }
            col = col.child(notice(&t, "DOCKER", lines));
        }

        // Top owners
        let ranked = a.attribution.ranked();
        let max = ranked
            .first()
            .map(|id| a.attribution.total(*id))
            .unwrap_or(1)
            .max(1) as f64;
        let mut rows = div().flex().flex_col();
        for (i, id) in ranked.iter().copied().take(10).enumerate() {
            let d = owner_def(id);
            let total = a.attribution.total(id);
            rows = rows.child(
                div()
                    .id(("ov-owner", i))
                    .flex()
                    .items_center()
                    .gap_3()
                    .py_1()
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.bg))
                    .child(
                        div()
                            .size(px(11.))
                            .flex_none()
                            .bg(owner_color(&t, &self.ranks, id)),
                    )
                    .child(
                        div()
                            .w(px(260.))
                            .flex_none()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(d.name),
                    )
                    .child(div().flex_1().child(bar(
                        &t,
                        total as f64 / max,
                        owner_color(&t, &self.ranks, id),
                    )))
                    .child(
                        div()
                            .w(px(80.))
                            .flex_none()
                            .flex()
                            .justify_end()
                            .child(bytes(total)),
                    )
                    .child(
                        div()
                            .w(px(100.))
                            .flex_none()
                            .flex()
                            .justify_end()
                            .child(badge(d.risk.label(), risk_color(&t, d.risk))),
                    )
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                        v.owner_sel = Some(id);
                        v.screen = Screen::Owners;
                        cx.notify();
                    })),
            );
        }
        col = col.child(
            panel(&t)
                .flex()
                .flex_col()
                .gap_2()
                .child(text(&t, "WHAT IS USING THE SPACE"))
                .child(rows),
        );

        div()
            .id("overview")
            .size_full()
            .overflow_y_scroll()
            .child(col)
            .into_any_element()
    }

    /// First-run screen: one Full Disk Access grant instead of a macOS prompt
    /// for every protected folder.
    fn access_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let bundle = diskette_platform::app_bundle_path();
        let where_ = bundle
            .as_ref()
            .map(|b| short_path(&b.to_string_lossy(), &self.home_shown()))
            .unwrap_or_else(|| "Diskette".into());
        let step = |n: &'static str, body: String| {
            div()
                .flex()
                .gap_3()
                .child(div().flex_none().w(px(22.)).text_color(t.accent).child(n))
                .child(div().flex_1().child(body))
        };
        let mut actions = div().flex().gap_2().child(
            button("fda-open", "OPEN PRIVACY SETTINGS", t, true).on_click(
                |_: &ClickEvent, _, cx: &mut App| {
                    cx.open_url(diskette_platform::FULL_DISK_ACCESS_URL)
                },
            ),
        );
        if let Some(b) = bundle.clone() {
            actions = actions.child(
                button("fda-reveal", "SHOW DISKETTE.APP", t, false)
                    .on_click(move |_: &ClickEvent, _, cx: &mut App| cx.reveal_path(&b)),
            );
        }
        actions = actions.child(div().flex_1()).child(
            button("fda-skip", "SCAN WITHOUT IT", t, false).on_click(cx.listener(
                |v, _: &ClickEvent, _, cx| {
                    v.start_scan(Scope::Disk, cx);
                },
            )),
        );
        panel(&t)
            .p_4()
            .flex()
            .flex_col()
            .gap_4()
            .child(heading(&t, "ONE PERMISSION, THEN EVERYTHING"))
            .child(text(
                &t,
                "macOS guards your Desktop, Documents, Downloads, iCloud Drive and every \
                 app's private data. Without Full Disk Access it asks about each one \
                 separately. Grant it once and Diskette can measure the whole disk \
                 without any more prompts.",
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(step(
                        "1",
                        "Open Privacy & Security > Full Disk Access.".into(),
                    ))
                    .child(step(
                        "2",
                        format!(
                            "Turn on Diskette. If it isn't listed, press + and choose {where_}."
                        ),
                    ))
                    .child(step(
                        "3",
                        "Come back here. Diskette notices within a few seconds and starts \
                         scanning (if macOS offers Quit & Reopen, accept it)."
                            .into(),
                    )),
            )
            .child(actions)
            .child(dim(
                &t,
                "Scanning without it skips the protected folders, so macOS won't prompt; \
                 their space shows up as \"not seen in files\".",
            ))
            .into_any_element()
    }

    fn progress_view(&self, r: &RunningScan) -> AnyElement {
        let t = self.theme;
        let p = &r.progress;
        let alloc = p.alloc.load(std::sync::atomic::Ordering::Relaxed);
        let stage = r.stage.lock().unwrap().clone();
        let scanning_done = p.done.load(std::sync::atomic::Ordering::Relaxed);
        // A stepped, chunky progress strip: 32 cells that fill and wrap.
        let step = (r.started.elapsed().as_millis() / 120) as usize % 33;
        let mut strip = div().flex().gap(px(2.)).h(px(18.));
        for i in 0..32 {
            let on = if scanning_done { true } else { i < step };
            strip = strip.child(
                div()
                    .w(px(14.))
                    .h_full()
                    .border_1()
                    .border_color(t.border)
                    .when(on, |d| d.bg(t.accent)),
            );
        }
        let tops = p.top_folders(12);
        let max = tops.first().map(|x| x.1).unwrap_or(1).max(1) as f64;
        let mut list = div().flex().flex_col().gap_1();
        for (name, b) in tops {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .w(px(220.))
                            .flex_none()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(name),
                    )
                    .child(div().flex_1().child(bar(&t, b as f64 / max, t.accent)))
                    .child(
                        div()
                            .w(px(80.))
                            .flex_none()
                            .flex()
                            .justify_end()
                            .child(bytes(b)),
                    ),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                panel(&t)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(heading(&t, format!("SCANNING {}", r.scope.label())))
                    .child(strip)
                    .child(text(
                        &t,
                        format!(
                            "{} files  ·  {} folders  ·  {}  ·  {}",
                            count(p.files.load(std::sync::atomic::Ordering::Relaxed)),
                            count(p.dirs.load(std::sync::atomic::Ordering::Relaxed)),
                            bytes(alloc),
                            duration(r.started.elapsed())
                        ),
                    ))
                    .child(dim(
                        &t,
                        if scanning_done {
                            stage
                        } else {
                            "Reading folders".into()
                        },
                    )),
            )
            .child(
                panel(&t)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(text(&t, "LARGEST SO FAR"))
                    .child(list),
            )
            .into_any_element()
    }

    // ------------------------------------------------------------ owners

    fn owners_screen(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let Some(a) = &self.analysis else {
            return self.waiting();
        };
        let ranked = a.attribution.ranked();
        let sel = self.owner_sel.or(ranked.first().copied());
        let mut list = div()
            .id("owner-list")
            .flex()
            .flex_col()
            .w(px(380.))
            .flex_none()
            .h_full()
            .overflow_y_scroll();
        for (i, id) in ranked.iter().copied().enumerate() {
            let d = owner_def(id);
            let active = sel == Some(id);
            list = list.child(
                div()
                    .id(("owner", i))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .cursor_pointer()
                    .border_b_1()
                    .border_color(t.border)
                    .when(active, |s| s.bg(t.accent).text_color(t.on_accent))
                    .when(!active, |s| s.hover(move |s| s.bg(t.bg)))
                    .child(
                        div()
                            .size(px(11.))
                            .flex_none()
                            .bg(owner_color(&t, &self.ranks, id)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(d.name),
                    )
                    .child(div().flex_none().child(bytes(a.attribution.total(id))))
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                        v.owner_sel = Some(id);
                        cx.notify();
                    })),
            );
        }
        let detail = match sel {
            Some(id) => self.owner_detail(a, id, cx),
            None => dim(&t, "Nothing found.").into_any_element(),
        };
        div()
            .flex()
            .gap_4()
            .size_full()
            .child(panel(&t).p_0().h_full().child(list))
            .child(div().flex_1().h_full().min_w(px(0.)).child(detail))
            .into_any_element()
    }

    fn owner_detail(&self, a: &Analysis, id: OwnerId, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let d = owner_def(id);
        let home = self.home_shown();
        let mut col = div()
            .id("owner-detail")
            .flex()
            .flex_col()
            .gap_3()
            .h_full()
            .overflow_y_scroll();
        col = col.child(
            panel(&t)
                .flex()
                .flex_col()
                .gap_2()
                .child(heading(&t, d.name))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(text(&t, bytes(a.attribution.total(id))))
                        .child(dim(&t, d.category.label()))
                        .child(badge(d.risk.label(), risk_color(&t, d.risk))),
                )
                .child(dim(&t, d.hint)),
        );

        if Some(id) == owner_id("trash") {
            col = col.child(
                panel(&t)
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div().flex_1().child(dim(
                            &t,
                            "Finder hides items whose names start with a dot, so its Trash window can look empty while these still use space.",
                        )),
                    )
                    .child(button("owner-empty-trash", "EMPTY TRASH", t, true).on_click(
                        cx.listener(|v, _: &ClickEvent, _, cx| {
                            v.ask_empty_trash();
                            cx.notify();
                        }),
                    )),
            );
        }

        if Some(id) == owner_id("docker") {
            let dk = &a.docker;
            let mut p = panel(&t)
                .flex()
                .flex_col()
                .gap_1()
                .child(text(&t, "INSIDE THE DOCKER VM"));
            if let Some(vm) = &dk.vm_disk {
                p = p.child(dim(
                    &t,
                    format!(
                        "{}: {} on disk, {} maximum",
                        short_path(&diskette_core::display_path(&vm.path), &home),
                        bytes(vm.alloc),
                        bytes(vm.logical)
                    ),
                ));
            }
            if dk.running {
                for r in &dk.rows {
                    p = p.child(
                        div()
                            .flex()
                            .gap_3()
                            .child(div().w(px(140.)).child(r.kind.clone()))
                            .child(div().w(px(90.)).child(format!("{} total", r.total)))
                            .child(div().w(px(90.)).child(bytes(r.size)))
                            .child(dim(&t, format!("{} reclaimable", bytes(r.reclaimable)))),
                    );
                }
                p = p.child(dim(
                    &t,
                    format!(
                        "Freed inside the VM, not yet returned to macOS: {}",
                        bytes(dk.vm_slack())
                    ),
                ));
            } else {
                p = p.child(dim(
                    &t,
                    dk.error
                        .clone()
                        .unwrap_or_else(|| "Docker is not running.".into()),
                ));
            }
            col = col.child(p);
        }

        if Some(id) == owner_id("simulators") && !a.sims.is_empty() {
            let mut sims: Vec<(String, u64, bool)> = a
                .sims
                .iter()
                .map(|s| {
                    let size = a
                        .tree
                        .find(&s.device_dir())
                        .map(|n| a.tree.node(n).alloc)
                        .unwrap_or(0);
                    (format!("{}  ·  {}", s.name, s.runtime), size, s.available)
                })
                .collect();
            sims.sort_by_key(|s| std::cmp::Reverse(s.1));
            let mut p = panel(&t)
                .flex()
                .flex_col()
                .gap_1()
                .child(text(&t, "SIMULATOR DEVICES"));
            for (name, size, ok) in sims.into_iter().take(40) {
                p = p.child(
                    div()
                        .flex()
                        .gap_3()
                        .child(div().flex_1().child(name))
                        .when(!ok, |d| d.child(badge("UNAVAILABLE", t.danger)))
                        .child(div().w(px(80.)).flex().justify_end().child(bytes(size))),
                );
            }
            col = col.child(p);
        }

        let items = a.attribution.items(id);
        let mut p = panel(&t).flex().flex_col().gap_1().child(text(
            &t,
            format!("WHERE ({} places)", count(items.len() as u64)),
        ));
        for (i, &node) in items.iter().take(60).enumerate() {
            let n = a.tree.node(node);
            if n.alloc == 0 {
                continue;
            }
            p = p.child(
                div()
                    .id(("owner-item", i))
                    .flex()
                    .gap_3()
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.bg))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(short_path(&a.tree.display_path(node), &home)),
                    )
                    .child(
                        div()
                            .w(px(80.))
                            .flex_none()
                            .flex()
                            .justify_end()
                            .child(bytes(n.alloc)),
                    )
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                        v.open_in_explorer(node);
                        cx.notify();
                    })),
            );
        }
        col.child(p).into_any_element()
    }

    // ------------------------------------------------------------ explorer

    fn explorer(&self, viewport: (f32, f32), cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let Some(a) = &self.analysis else {
            return self.waiting();
        };
        let tree = &a.tree;
        let dir = self.dir;
        let node = tree.node(dir);

        // Breadcrumb
        let mut crumbs = div().flex().flex_wrap().items_center().gap_1();
        for (i, id) in tree.ancestry(dir).into_iter().enumerate() {
            let name = if id == ROOT {
                diskette_core::display_path(&tree.root)
            } else {
                tree.node(id).name.to_string()
            };
            if i > 0 {
                crumbs = crumbs.child(dim(&t, "/"));
            }
            crumbs = crumbs.child(
                div()
                    .id(("crumb", i))
                    .px_1()
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.accent).text_color(t.on_accent))
                    .child(name)
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                        v.dir = id;
                        v.selected = None;
                        cx.notify();
                    })),
            );
        }

        // List of children
        let max = node
            .children
            .first()
            .map(|c| tree.node(*c).alloc)
            .unwrap_or(1)
            .max(1) as f64;
        let mut list = div()
            .id("explorer-list")
            .flex()
            .flex_col()
            .h_full()
            .overflow_y_scroll();
        let (tiles, _, _) = treemap_kids(tree, dir);
        for (i, &c) in node.children.iter().take(LIST_LIMIT).enumerate() {
            let n = tree.node(c);
            let active = self.selected == Some(c);
            let color = if i < tiles.len() {
                tile_color(&t, i)
            } else {
                t.owners[5]
            };
            let mut tags = String::new();
            if n.has(flags::LOCKED) {
                tags.push_str(" [LOCKED]");
            }
            if n.has(flags::SPARSE) {
                tags.push_str(&format!(" [SPARSE {} max]", bytes(n.logical)));
            }
            if n.has(flags::CLONED) {
                tags.push_str(" [CLONE]");
            }
            if n.has(flags::DATALESS) {
                tags.push_str(" [ICLOUD]");
            }
            list = list.child(
                div()
                    .id(("row", i))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py(px(3.))
                    .cursor_pointer()
                    .when(active, |s| s.bg(t.accent).text_color(t.on_accent))
                    .when(!active, |s| s.hover(move |s| s.bg(t.bg)))
                    .child(div().size(px(9.)).flex_none().bg(color))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(format!(
                                "{}{}{}",
                                n.name,
                                if n.is_dir() { "/" } else { "" },
                                tags
                            )),
                    )
                    .child(
                        div()
                            .w(px(90.))
                            .flex_none()
                            .child(bar(&t, n.alloc as f64 / max, color)),
                    )
                    .child(
                        div()
                            .w(px(76.))
                            .flex_none()
                            .flex()
                            .justify_end()
                            .child(bytes(n.alloc)),
                    )
                    .on_click(cx.listener(move |v, e: &ClickEvent, _, cx| {
                        let is_dir = v.analysis.as_ref().is_some_and(|a| a.tree.node(c).is_dir());
                        if is_dir && e.click_count() >= 2 {
                            v.dir = c;
                            v.selected = None;
                        } else {
                            v.selected = Some(c);
                        }
                        cx.notify();
                    })),
            );
        }
        if node.children.len() > LIST_LIMIT {
            list = list.child(
                dim(
                    &t,
                    format!(
                        "… {} more",
                        count((node.children.len() - LIST_LIMIT) as u64)
                    ),
                )
                .px_2(),
            );
        }
        if node.own_files > 0 {
            list = list.child(
                dim(
                    &t,
                    format!(
                        "({} smaller files: {})",
                        count(node.own_files),
                        bytes(node.own_alloc)
                    ),
                )
                .px_2()
                .py_1(),
            );
        }
        if node.has(flags::LOCKED) {
            list = list.child(
                text(
                    &t,
                    "This folder is locked. Grant Full Disk Access and rescan.",
                )
                .text_color(t.danger)
                .px_2(),
            );
        }

        // Selection bar
        let sel_id = self.selected.unwrap_or(dir);
        let sel = tree.node(sel_id);
        let sel_path = tree.path(sel_id);
        let reveal_path = sel_path.clone();
        let sel_bar = panel(&t)
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(short_path(&tree.display_path(sel_id), &self.home_shown())),
                    )
                    .child(dim(
                        &t,
                        format!(
                            "{}  ·  {} files  ·  {}",
                            bytes(sel.alloc),
                            count(sel.files),
                            owner_def(sel.owner).name
                        ),
                    )),
            )
            .child(
                button("reveal", "REVEAL", t, false)
                    .on_click(move |_: &ClickEvent, _, cx: &mut App| cx.reveal_path(&reveal_path)),
            )
            .when(sel_id != ROOT, |d| {
                d.child(
                    button("trash", "MOVE TO TRASH", t, false)
                        .text_color(t.danger)
                        .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                            v.ask_trash(sel_id);
                            cx.notify();
                        })),
                )
            });

        div()
            .flex()
            .flex_col()
            .gap_3()
            .size_full()
            .child(crumbs)
            .child(
                div()
                    .flex()
                    .gap_3()
                    .flex_1()
                    .min_h(px(0.))
                    .child(
                        panel(&t)
                            .p_0()
                            .w(relative(0.46))
                            .flex_none()
                            .h_full()
                            .child(list),
                    )
                    .child({
                        // Pixel size of the map, from the window: used for its
                        // aspect ratio and to decide which tiles get labels.
                        let content_w = viewport.0 - 190.0 - 2.0 - 32.0;
                        let map_w = (content_w * 0.54 - 12.0 - 4.0).max(100.0);
                        let map_h =
                            (viewport.1 - 52.0 - 26.0 - 32.0 - 20.0 - 24.0 - 64.0 - 4.0).max(100.0);
                        self.treemap(a, map_w, map_h, cx)
                    }),
            )
            .child(sel_bar)
            .into_any_element()
    }

    /// Squarified treemap of the current folder. Big folders show their own
    /// largest children inside them; slivers are merged into one block.
    fn treemap(&self, a: &Analysis, map_w: f32, map_h: f32, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let tree = &a.tree;
        let node = tree.node(self.dir);
        let (kids, rest, rest_n) = treemap_kids(tree, self.dir);
        let mut values: Vec<f64> = kids.iter().map(|c| tree.node(*c).alloc as f64).collect();
        if rest > 0 {
            values.push(rest as f64);
        }
        let aspect = (map_w / map_h).clamp(0.25, 5.0) as f64;
        let rects = squarify(&values, Rect::new(0.0, 0.0, aspect, 1.0));
        let total = node.alloc.max(1) as f64;
        let mut map = div()
            .id("treemap")
            .flex_1()
            .h_full()
            .relative()
            .bg(t.panel)
            .border_2()
            .border_color(t.border)
            .overflow_hidden()
            .text_size(px(BODY));
        for (i, r) in rects.iter().enumerate() {
            let pw = (r.w / aspect) as f32 * map_w;
            let ph = r.h as f32 * map_h;
            let place = |d: Stateful<Div>| {
                d.absolute()
                    .left(relative((r.x / aspect) as f32))
                    .top(relative(r.y as f32))
                    .w(relative((r.w / aspect) as f32))
                    .h(relative(r.h as f32))
                    .p(px(1.))
            };
            if i >= kids.len() {
                // Everything too small to draw on its own.
                map = map.child(
                    place(div().id("tm-rest")).child(
                        div()
                            .size_full()
                            .bg(gpui::checkerboard(t.dim, 2.0))
                            .border_1()
                            .border_color(t.border)
                            .overflow_hidden()
                            .p_1()
                            .text_color(t.ink)
                            .when(pw > 60.0 && ph > 30.0, |d| {
                                d.child(div().whitespace_nowrap().bg(t.panel).px_1().child(
                                    format!(
                                        "{} smaller items · {}",
                                        count(rest_n as u64),
                                        bytes(rest)
                                    ),
                                ))
                            }),
                    ),
                );
                continue;
            }
            let c = kids[i];
            let n = tree.node(c);
            let color = tile_color(&t, i);
            let selected = self.selected == Some(c);
            let label = format!("{}{}", n.name, if n.is_dir() { "/" } else { "" });
            let size_line = format!("{}  {:.0}%", bytes(n.alloc), n.alloc as f64 / total * 100.0);
            let nested = n.is_dir() && pw >= 120.0 && ph >= 80.0 && n.children.len() > 1;

            let inner: Div = if nested {
                // Header strip with the folder's name, then its children.
                let body_w = pw - 4.0;
                let body_h = ph - 22.0;
                let mut body = div()
                    .flex_1()
                    .relative()
                    .bg(shade(color, 0.45))
                    .overflow_hidden();
                let sub: Vec<NodeId> = n
                    .children
                    .iter()
                    .copied()
                    .filter(|k| tree.node(*k).alloc as f64 >= n.alloc as f64 * 0.01)
                    .take(40)
                    .collect();
                let mut sub_vals: Vec<f64> =
                    sub.iter().map(|k| tree.node(*k).alloc as f64).collect();
                let shown: u64 = sub.iter().map(|k| tree.node(*k).alloc).sum();
                let sub_rest = n.alloc.saturating_sub(shown);
                if sub_rest > 0 {
                    sub_vals.push(sub_rest as f64);
                }
                let sub_aspect = (body_w / body_h.max(1.0)).clamp(0.25, 5.0) as f64;
                let sub_rects = squarify(&sub_vals, Rect::new(0.0, 0.0, sub_aspect, 1.0));
                for (j, sr) in sub_rects.iter().enumerate().take(sub.len()) {
                    let k = sub[j];
                    let kn = tree.node(k);
                    let iw = (sr.w / sub_aspect) as f32 * body_w;
                    let ih = sr.h as f32 * body_h;
                    let parent = c;
                    body = body.child(
                        div()
                            .id(("tmi", i * 1000 + j))
                            .absolute()
                            .left(relative((sr.x / sub_aspect) as f32))
                            .top(relative(sr.y as f32))
                            .w(relative((sr.w / sub_aspect) as f32))
                            .h(relative(sr.h as f32))
                            .p(px(1.))
                            .cursor_pointer()
                            .child(
                                div()
                                    .size_full()
                                    .bg(shade(color, if j % 2 == 0 { 0.92 } else { 0.78 }))
                                    .when(self.selected == Some(k), |d| {
                                        d.border_2().border_color(t.ink)
                                    })
                                    .overflow_hidden()
                                    .px_1()
                                    .text_color(t.on_color)
                                    .when(iw > 54.0 && ih > 16.0, |d| {
                                        d.child(
                                            div().whitespace_nowrap().child(kn.name.to_string()),
                                        )
                                    })
                                    .when(iw > 54.0 && ih > 32.0, |d| {
                                        d.child(div().whitespace_nowrap().child(bytes(kn.alloc)))
                                    }),
                            )
                            .on_hover(cx.listener(move |v, on: &bool, _, cx| {
                                if *on {
                                    v.hovered = Some(k);
                                } else if v.hovered == Some(k) {
                                    v.hovered = Some(parent);
                                }
                                cx.notify();
                            }))
                            .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                v.open_or_select(k);
                                cx.notify();
                            })),
                    );
                }
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .bg(color)
                    .border_1()
                    .border_color(t.border)
                    .when(selected, |d| d.border_2().border_color(t.ink))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .h(px(20.))
                            .px_1()
                            .gap_2()
                            .items_center()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(t.on_color)
                            .child(label)
                            .child(size_line),
                    )
                    .child(body)
            } else {
                let fill: gpui::Fill = if n.is_dir() {
                    color.into()
                } else {
                    pattern_slash(color, 2.0, 4.0).into()
                };
                div()
                    .size_full()
                    .bg(fill)
                    .border_1()
                    .border_color(t.border)
                    .when(selected, |d| d.border_2().border_color(t.ink))
                    .overflow_hidden()
                    .px_1()
                    .text_color(t.on_color)
                    .when(pw > 46.0 && ph > 16.0, |d| {
                        d.child(div().whitespace_nowrap().child(label))
                    })
                    .when(pw > 46.0 && ph > 32.0, |d| {
                        d.child(div().whitespace_nowrap().child(size_line))
                    })
            };

            map = map.child(
                place(div().id(("tm", i)))
                    .cursor_pointer()
                    .child(inner)
                    .on_hover(cx.listener(move |v, on: &bool, _, cx| {
                        if *on {
                            v.hovered = Some(c);
                        } else if v.hovered == Some(c) {
                            v.hovered = None;
                        }
                        cx.notify();
                    }))
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                        v.open_or_select(c);
                        cx.notify();
                    })),
            );
        }
        if kids.is_empty() {
            map = map.child(div().p_3().child(dim(&t, "Nothing large here.")));
        }
        // What the pointer is over, for tiles too small to label.
        if let Some(h) = self.hovered.filter(|h| tree.is_attached(*h)) {
            let hn = tree.node(h);
            map = map.child(
                div()
                    .absolute()
                    .left(px(6.))
                    .bottom(px(6.))
                    .max_w(relative(0.95))
                    .px_2()
                    .py_1()
                    .bg(t.panel)
                    .border_1()
                    .border_color(t.border)
                    .text_color(t.ink)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .child(format!(
                        "{}{}   {}   {:.1}%",
                        short_path(&tree.display_path(h), &self.home_shown()),
                        if hn.is_dir() { "/" } else { "" },
                        bytes(hn.alloc),
                        hn.alloc as f64 / total * 100.0
                    )),
            );
        }
        map.into_any_element()
    }

    /// Opens a folder, or selects a file.
    fn open_or_select(&mut self, id: NodeId) {
        let is_dir = self
            .analysis
            .as_ref()
            .is_some_and(|a| a.tree.node(id).is_dir());
        if is_dir {
            self.dir = id;
            self.selected = None;
            self.hovered = None;
        } else {
            self.selected = Some(id);
        }
    }

    // ------------------------------------------------------------ cleanup

    fn cleanup(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let Some(a) = &self.analysis else {
            return self.waiting();
        };
        let mut list = div()
            .id("cleanup-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .gap_1();
        let mut last_risk = None;
        for (i, s) in a.suggestions.iter().enumerate() {
            if last_risk != Some(s.risk) {
                last_risk = Some(s.risk);
                let header = match s.risk {
                    Risk::Safe => "SAFE  —  caches that rebuild themselves",
                    Risk::Rebuildable => "REBUILDABLE  —  a build or install brings these back",
                    Risk::Review => "REVIEW  —  check before removing; unticked by default",
                    Risk::Personal => "PERSONAL",
                };
                list = list.child(
                    div()
                        .pt_2()
                        .text_color(risk_color(&t, s.risk))
                        .child(header),
                );
            }
            let checked = self.checked.contains(&i);
            let actionable = s.is_actionable();
            let control: AnyElement = if actionable {
                div()
                    .id(("check", i))
                    .flex_none()
                    .w(px(26.))
                    .cursor_pointer()
                    .child(if checked { "[X]" } else { "[ ]" })
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                        if !v.checked.remove(&i) {
                            v.checked.insert(i);
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            } else if let ActionSpec::Reveal(p) = &s.action {
                let p = p.clone();
                button(("show", i), "SHOW", t, false)
                    .on_click(move |_: &ClickEvent, _, cx: &mut App| cx.reveal_path(&p))
                    .into_any_element()
            } else {
                div().w(px(26.)).into_any_element()
            };
            list = list.child(
                panel(&t)
                    .py_2()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(control)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(s.title.clone()),
                            )
                            .child(dim(&t, s.detail.clone())),
                    )
                    .child(badge(s.risk.label(), risk_color(&t, s.risk)))
                    .child(
                        div()
                            .w(px(80.))
                            .flex_none()
                            .flex()
                            .justify_end()
                            .child(bytes(s.bytes)),
                    ),
            );
        }
        if a.suggestions.is_empty() {
            list = list.child(panel(&t).child(text(&t, "Nothing to clean up. Nice.")));
        }
        let picks: Vec<usize> = {
            let mut v: Vec<usize> = self
                .checked
                .iter()
                .copied()
                .filter(|i| *i < a.suggestions.len())
                .collect();
            v.sort_unstable();
            v
        };
        let total: u64 = picks.iter().map(|i| a.suggestions[*i].bytes).sum();
        let footer = panel(&t)
            .flex()
            .items_center()
            .gap_3()
            .child(text(&t, format!("{} selected", picks.len())))
            .child(heading(&t, format!("FREE {}", bytes(total))))
            .child(div().flex_1())
            .child(dim(
                &t,
                "Files go to the Trash. Commands run with each tool's own cleanup.",
            ))
            .when(!picks.is_empty(), |d| {
                d.child(button("clean", "CLEAN UP", t, true).on_click(cx.listener(
                    move |v, _: &ClickEvent, _, cx| {
                        v.sheet = Some(Sheet::ConfirmCleanup {
                            picks: picks.clone(),
                            bytes: total,
                        });
                        cx.notify();
                    },
                )))
            });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .size_full()
            .child(list)
            .child(footer)
            .into_any_element()
    }

    fn waiting(&self) -> AnyElement {
        let t = self.theme;
        panel(&t)
            .child(text(
                &t,
                if self.running.is_some() {
                    "Scanning… results appear here when it finishes."
                } else {
                    "No scan yet."
                },
            ))
            .into_any_element()
    }

    // ------------------------------------------------------------ sheets

    fn sheet_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = self.theme;
        let sheet = self.sheet.as_ref()?;
        let close = |label: &'static str| {
            button("sheet-close", label, t, false).on_click(cx.listener(
                |v, _: &ClickEvent, _, cx| {
                    v.sheet = None;
                    cx.notify();
                },
            ))
        };
        let body: Div = match sheet {
            Sheet::ConfirmTrash {
                title,
                paths,
                bytes: b,
            } => {
                let steps = vec![(title.clone(), ActionSpec::Trash(paths.clone()))];
                let label = title.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(heading(&t, "MOVE TO TRASH?"))
                    .child(text(&t, title.clone()))
                    .child(text(
                        &t,
                        format!(
                            "Frees {} once you empty the Trash. Finder's Put Back can restore it.",
                            bytes(*b)
                        ),
                    ))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(div().flex_1())
                            .child(close("CANCEL"))
                            .child(button("sheet-ok", "MOVE TO TRASH", t, true).on_click(
                                cx.listener(move |v, _: &ClickEvent, _, cx| {
                                    v.run_steps(
                                        format!("Moving {label} to the Trash"),
                                        steps.clone(),
                                        Vec::new(),
                                        cx,
                                    );
                                }),
                            )),
                    )
            }
            Sheet::ConfirmCleanup { picks, bytes: b } => {
                let a = self.analysis.as_ref()?;
                let run_picks = picks.clone();
                let steps: Vec<(String, ActionSpec)> = picks
                    .iter()
                    .map(|i| {
                        (
                            a.suggestions[*i].title.clone(),
                            a.suggestions[*i].action.clone(),
                        )
                    })
                    .collect();
                let mut items = div().flex().flex_col().gap_1();
                for i in picks.iter().take(14) {
                    let s = &a.suggestions[*i];
                    items = items.child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(s.title.clone()),
                            )
                            .child(badge(s.risk.label(), risk_color(&t, s.risk)))
                            .child(div().w(px(80.)).flex().justify_end().child(bytes(s.bytes))),
                    );
                }
                if picks.len() > 14 {
                    items = items.child(dim(&t, format!("and {} more", picks.len() - 14)));
                }
                let has_review = picks.iter().any(|i| a.suggestions[*i].risk == Risk::Review);
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(heading(&t, format!("CLEAN UP {}?", bytes(*b))))
                    .child(items)
                    .when(has_review, |d| {
                        d.child(text(&t, "Some items are marked REVIEW. Make sure you don't need them.").text_color(t.danger))
                    })
                    .child(dim(&t, "Files move to the Trash. Commands use each tool's own cleanup. Everything is logged in ~/Library/Logs/Diskette."))
                    .child(
                        div().flex().gap_2().child(div().flex_1()).child(close("CANCEL")).child(
                            button("sheet-ok", "CLEAN UP", t, true).on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                                v.run_steps("Cleaning up".into(), steps.clone(), run_picks.clone(), cx);
                            })),
                        ),
                    )
            }
            Sheet::ConfirmEmptyTrash { bytes: b } => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(heading(&t, "EMPTY THE TRASH?"))
                .child(text(
                    &t,
                    format!(
                        "Permanently deletes {} in the Trash, including hidden items Finder doesn't show (names starting with a dot, like .ollama).",
                        bytes(*b)
                    ),
                ))
                .child(text(&t, "This can't be undone.").text_color(t.danger))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(div().flex_1())
                        .child(close("CANCEL"))
                        .child(
                            button("sheet-empty", "EMPTY TRASH", t, true).on_click(cx.listener(
                                |v, _: &ClickEvent, _, cx| {
                                    v.run_steps(
                                        "Emptying the Trash".into(),
                                        vec![("Empty the Trash".into(), ActionSpec::EmptyTrash)],
                                        Vec::new(),
                                        cx,
                                    );
                                },
                            )),
                        ),
                ),
            Sheet::Working { title, job, .. } => {
                let current = job.current.lock().unwrap().clone();
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(heading(&t, "WORKING…"))
                    .child(text(&t, title.clone()))
                    .child(dim(&t, current))
            }
            Sheet::Report {
                title,
                headline,
                lines,
                trash,
            } => {
                let mut l = div()
                    .id("report-lines")
                    .flex()
                    .flex_col()
                    .gap_1()
                    .max_h(px(340.))
                    .overflow_y_scroll();
                for line in lines {
                    let color = if line.starts_with("FAIL") {
                        t.danger
                    } else {
                        t.dim
                    };
                    l = l.child(div().text_color(color).child(line.clone()));
                }
                let trash_dir = self.home.join(".Trash");
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(heading(&t, title.to_uppercase()))
                    .child(text(&t, headline.clone()))
                    .when(!lines.is_empty(), |d| d.child(l))
                    .when(*trash && self.running.is_some(), |d| {
                        d.child(dim(
                            &t,
                            "Rescanning in the background so the numbers stay true.",
                        ))
                    })
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(div().flex_1())
                            .when(*trash, |d| {
                                d.child(button("sheet-trash", "OPEN TRASH", t, false).on_click(
                                    move |_: &ClickEvent, _, cx: &mut App| {
                                        cx.open_with_system(&trash_dir)
                                    },
                                ))
                                .child(
                                    button("sheet-empty-trash", "EMPTY TRASH", t, false).on_click(
                                        cx.listener(|v, _: &ClickEvent, _, cx| {
                                            v.ask_empty_trash();
                                            cx.notify();
                                        }),
                                    ),
                                )
                            })
                            .child(close("DONE")),
                    )
            }
        };
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .bg(rgba(0x0000_0088))
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .child(panel(&t).w(px(620.)).p_4().child(body))
                .into_any_element(),
        )
    }
}

/// The children of a folder that get their own treemap tile (largest first,
/// at least 0.4% of the folder each, at most 60), plus the bytes and count of
/// the rest.
fn treemap_kids(tree: &diskette_core::Tree, dir: NodeId) -> (Vec<NodeId>, u64, usize) {
    let node = tree.node(dir);
    let total = node.alloc.max(1) as f64;
    let mut shown = Vec::new();
    let mut rest = node.own_alloc;
    let mut rest_n = node.own_files as usize;
    for &c in &node.children {
        let a = tree.node(c).alloc;
        if a == 0 {
            continue;
        }
        if shown.len() < 60 && (shown.is_empty() || a as f64 / total >= 0.004) {
            shown.push(c);
        } else {
            rest += a;
            rest_n += 1;
        }
    }
    (shown, rest, rest_n)
}

/// Palette colour for the i-th treemap tile (and its list swatch).
fn tile_color(t: &Theme, i: usize) -> Rgba {
    t.owners[i % 5]
}

/// The same hue, darker (f < 1).
fn shade(c: Rgba, f: f32) -> Rgba {
    Rgba {
        r: c.r * f,
        g: c.g * f,
        b: c.b * f,
        a: c.a,
    }
}

fn notice(t: &Theme, title: &'static str, lines: Vec<String>) -> Div {
    let mut p = panel(t).flex().flex_col().gap_1().child(text(t, title));
    for l in lines {
        p = p.child(dim(t, l));
    }
    p
}

/// A tiny floppy disk drawn with boxes.
fn logo(t: &Theme) -> Div {
    div()
        .size(px(22.))
        .flex_none()
        .bg(t.ink)
        .relative()
        .child(
            div()
                .absolute()
                .left(px(5.))
                .top(px(2.))
                .w(px(11.))
                .h(px(7.))
                .bg(t.panel),
        )
        .child(
            div()
                .absolute()
                .left(px(12.))
                .top(px(3.))
                .w(px(2.))
                .h(px(5.))
                .bg(t.ink),
        )
        .child(
            div()
                .absolute()
                .left(px(4.))
                .top(px(12.))
                .w(px(14.))
                .h(px(8.))
                .bg(t.panel),
        )
}

impl Render for DisketteView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let vs = window.viewport_size();
        let viewport = (f32::from(vs.width), f32::from(vs.height));
        let t = self.theme;
        let body = match self.screen {
            Screen::Overview => self.overview(cx),
            Screen::Owners => self.owners_screen(cx),
            Screen::Explorer => self.explorer(viewport, cx),
            Screen::Cleanup => self.cleanup(cx),
        };
        let sheet = self.sheet_view(cx);
        div()
            .key_context("Diskette")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::act_overview))
            .on_action(cx.listener(Self::act_owners))
            .on_action(cx.listener(Self::act_explorer))
            .on_action(cx.listener(Self::act_cleanup))
            .on_action(cx.listener(Self::act_scan_disk))
            .on_action(cx.listener(Self::act_scan_home))
            .on_action(cx.listener(Self::act_rescan))
            .on_action(cx.listener(Self::act_stop))
            .on_action(cx.listener(Self::act_theme))
            .on_action(cx.listener(Self::act_up))
            .on_action(cx.listener(Self::act_close_sheet))
            .on_action(cx.listener(Self::act_trash))
            .on_action(cx.listener(Self::act_reveal))
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.ink)
            .font_family(FONT)
            .text_size(px(BODY))
            .child(self.header(cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h(px(0.))
                    .child(self.sidebar(cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .h_full()
                            .p_4()
                            .overflow_hidden()
                            .child(body),
                    ),
            )
            .child(self.status_bar())
            .when_some(sheet, |d, s| d.child(s))
    }
}

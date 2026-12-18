//! Diskette: see what is really filling your Mac's disk.

mod model;
mod theme;
mod ui;

use gpui::{
    App, AppContext, Bounds, KeyBinding, Menu, MenuItem, QuitMode, TaskExt, TitlebarOptions,
    WindowBounds, WindowOptions, px, size,
};
use gpui_platform::application;
use std::borrow::Cow;
use ui::*;

static FONT_BYTES: &[u8] = include_bytes!("../assets/DepartureMono-Regular.otf");

fn main() {
    application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            if let Err(e) = cx.text_system().add_fonts(vec![Cow::Borrowed(FONT_BYTES)]) {
                eprintln!("diskette: could not load the pixel font: {e:#}");
            }

            cx.on_action(|_: &Quit, cx: &mut App| cx.quit());
            cx.bind_keys([
                KeyBinding::new("cmd-1", ShowOverview, None),
                KeyBinding::new("cmd-2", ShowOwners, None),
                KeyBinding::new("cmd-3", ShowExplorer, None),
                KeyBinding::new("cmd-4", ShowCleanup, None),
                KeyBinding::new("cmd-r", Rescan, None),
                KeyBinding::new("cmd-.", StopScan, None),
                KeyBinding::new("cmd-t", ToggleTheme, None),
                KeyBinding::new("cmd-up", GoUp, None),
                KeyBinding::new("backspace", GoUp, None),
                KeyBinding::new("escape", CloseSheet, None),
                KeyBinding::new("cmd-backspace", TrashSelected, None),
                KeyBinding::new("cmd-shift-r", RevealSelected, None),
                KeyBinding::new("cmd-q", Quit, None),
            ]);
            cx.set_menus([
                Menu::new("Diskette").items([MenuItem::action("Quit Diskette", Quit)]),
                Menu::new("Scan").items([
                    MenuItem::action("Scan Whole Disk", ScanDisk),
                    MenuItem::action("Scan Home Folder", ScanHome),
                    MenuItem::separator(),
                    MenuItem::action("Rescan", Rescan),
                    MenuItem::action("Stop Scan", StopScan),
                ]),
                Menu::new("View").items([
                    MenuItem::action("Overview", ShowOverview),
                    MenuItem::action("Owners", ShowOwners),
                    MenuItem::action("Explorer", ShowExplorer),
                    MenuItem::action("Cleanup", ShowCleanup),
                    MenuItem::separator(),
                    MenuItem::action("Switch Theme", ToggleTheme),
                ]),
                Menu::new("Item").items([
                    MenuItem::action("Reveal in Finder", RevealSelected),
                    MenuItem::action("Move to Trash", TrashSelected),
                    MenuItem::action("Enclosing Folder", GoUp),
                ]),
            ]);

            let bounds = Bounds::centered(None, size(px(1240.), px(820.)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Diskette".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| DisketteView::new(window, cx)),
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}

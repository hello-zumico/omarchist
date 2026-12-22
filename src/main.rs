use gpui::{App, AppContext, Bounds, WindowBounds, WindowOptions, point, px, size};
use gpui_component::{Root, TitleBar};
use omarchist::cli::{CliArgs, ViewOption};
use omarchist::system::config::config_setup;
use omarchist::system::config::hypr_setup;
use omarchist::system::instance;
use omarchist::system::omarchy_paths;
use omarchist::system::ui_theme_watcher;
use omarchist::ui::app_events::{self, AppEvent, AppEvents};
use omarchist::ui::app_view::ActivePage;
use omarchist::ui::menu::app_menu;
use omarchist::{CombinedAssets, MainTitleBar, MainWindowView, OmarchyUpdates};
use std::process::ExitCode;

/// The page to open: `--view` wins, then the startup page set in Settings
/// (or the page shown last), then the Dashboard. `--view settings` opens
/// the Settings dialog over the startup page.
fn cli_args_to_active_page(args: &CliArgs, settings: &config_setup::SettingsSchema) -> ActivePage {
    match args.view {
        Some(ViewOption::Dashboard) => ActivePage::Dashboard,
        Some(ViewOption::Config) => ActivePage::Configuration,
        Some(ViewOption::Keybinds) => ActivePage::Keybinds,
        Some(ViewOption::Flows) => ActivePage::Flows,
        Some(ViewOption::Plugins) => ActivePage::Plugins,
        Some(ViewOption::About) => ActivePage::About,
        Some(ViewOption::Omarchy) => ActivePage::Omarchy,
        Some(ViewOption::Themes) => {
            if let Some(ref theme_name) = args.theme {
                ActivePage::ThemeEdit(theme_name.clone())
            } else {
                ActivePage::Themes
            }
        }
        Some(ViewOption::Settings) | None => {
            let name = match settings.settings.startup_page.as_str() {
                "last" => settings.metadata.last_page.as_deref().unwrap_or("themes"),
                name => name,
            };
            ActivePage::from_view_name(name).unwrap_or(ActivePage::Dashboard)
        }
    }
}

/// Saves the "Look" in Settings and applies it: a forced light or dark
/// mode, or `omarchy` to follow the desktop theme again.
fn set_theme_mode(mode: &str, cx: &mut App) {
    let mode = mode.to_string();
    if let Err(e) = config_setup::update_settings(move |s| s.theme_mode = mode.clone()) {
        eprintln!("Failed to save the appearance setting: {e}");
    }
    ui_theme_watcher::apply_ui_theme(cx);
    cx.refresh_windows();
}

fn fit_saved_bounds(
    bounds: Bounds<gpui::Pixels>,
    visible: Bounds<gpui::Pixels>,
) -> Bounds<gpui::Pixels> {
    let width = bounds.size.width.as_f32().min(visible.size.width.as_f32());
    let height = bounds
        .size
        .height
        .as_f32()
        .min(visible.size.height.as_f32());
    let margin_x = 48.0_f32.min(visible.size.width.as_f32() / 2.0);
    let margin_y = 48.0_f32.min(visible.size.height.as_f32() / 2.0);
    let min_x = visible.origin.x.as_f32() - width + margin_x;
    let max_x = visible.origin.x.as_f32() + visible.size.width.as_f32() - margin_x;
    let min_y = visible.origin.y.as_f32();
    let max_y = visible.origin.y.as_f32() + visible.size.height.as_f32() - margin_y;
    let x = if width >= visible.size.width.as_f32() {
        visible.origin.x.as_f32()
    } else {
        bounds.origin.x.as_f32().clamp(min_x, max_x)
    };
    let y = if height >= visible.size.height.as_f32() {
        visible.origin.y.as_f32()
    } else {
        bounds.origin.y.as_f32().clamp(min_y, max_y)
    };

    Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
}

fn restored_window_geometry(
    metadata: &config_setup::Metadata,
    cx: &App,
) -> Option<config_setup::WindowGeometry> {
    let mut geometry = metadata.window_geometry.clone()?;
    if !geometry.is_valid() {
        return None;
    }
    if let Some(display) = cx.primary_display() {
        let bounds = fit_saved_bounds(
            Bounds::new(
                point(px(geometry.x), px(geometry.y)),
                size(px(geometry.width), px(geometry.height)),
            ),
            display.visible_bounds(),
        );
        geometry.x = bounds.origin.x.as_f32();
        geometry.y = bounds.origin.y.as_f32();
        geometry.width = bounds.size.width.as_f32();
        geometry.height = bounds.size.height.as_f32();
    }
    Some(geometry)
}

fn saved_window_bounds(geometry: Option<&config_setup::WindowGeometry>) -> Option<WindowBounds> {
    let geometry = geometry?;
    let bounds = Bounds::new(
        point(px(geometry.x), px(geometry.y)),
        size(px(geometry.width), px(geometry.height)),
    );
    match geometry.mode.as_str() {
        "maximized" => Some(WindowBounds::Maximized(bounds)),
        "fullscreen" => Some(WindowBounds::Fullscreen(bounds)),
        _ => Some(WindowBounds::Windowed(bounds)),
    }
}

fn client_window_geometry(client: &serde_json::Value) -> Option<config_setup::WindowGeometry> {
    let at = client.get("at")?.as_array()?;
    let size = client.get("size")?.as_array()?;
    let mode = match client.get("fullscreen").and_then(|value| value.as_i64()) {
        Some(1) => "maximized",
        Some(2) => "fullscreen",
        _ => "windowed",
    };
    Some(config_setup::WindowGeometry {
        mode: mode.into(),
        floating: client
            .get("floating")
            .and_then(|value| value.as_bool())
            .unwrap_or(false),
        x: at.first()?.as_f64()? as f32,
        y: at.get(1)?.as_f64()? as f32,
        width: size.first()?.as_f64()? as f32,
        height: size.get(1)?.as_f64()? as f32,
    })
}

fn compositor_window(app_id: &str) -> Option<(String, config_setup::WindowGeometry)> {
    let output = std::process::Command::new("hyprctl")
        .args(["-j", "clients"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let clients: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    clients.as_array()?.iter().find_map(|client| {
        let class_matches = client.get("class").and_then(|value| value.as_str()) == Some(app_id);
        let initial_class_matches =
            client.get("initialClass").and_then(|value| value.as_str()) == Some(app_id);
        let address = client.get("address").and_then(|value| value.as_str());
        (class_matches || initial_class_matches)
            .then(|| {
                address.and_then(|address| {
                    client_window_geometry(client).map(|geometry| (address.into(), geometry))
                })
            })
            .flatten()
    })
}

fn compositor_window_geometry(app_id: &str) -> Option<config_setup::WindowGeometry> {
    compositor_window(app_id).map(|(_, geometry)| geometry)
}

fn restore_compositor_geometry(app_id: &str, geometry: &config_setup::WindowGeometry) {
    let Some((address, _)) = compositor_window(app_id) else {
        return;
    };
    let eval = if geometry.floating {
        format!(
            "local w = \"address:{address}\"; \
             hl.dispatch(hl.dsp.window.float({{ window = w, action = \"on\" }})); \
             hl.dispatch(hl.dsp.window.resize({{ window = w, x = {width:.0}, y = {height:.0} }})); \
             hl.dispatch(hl.dsp.window.move({{ window = w, x = {x:.0}, y = {y:.0} }}))",
            address = address,
            x = geometry.x,
            y = geometry.y,
            width = geometry.width,
            height = geometry.height,
        )
    } else {
        let state = match geometry.mode.as_str() {
            "maximized" => 1,
            "fullscreen" => 2,
            _ => return,
        };
        format!(
            "local w = \"address:{address}\"; \
             hl.dispatch(hl.dsp.window.fullscreen_state({{ window = w, internal = {state}, client = {state} }}))",
            address = address,
            state = state,
        )
    };
    if let Err(e) = std::process::Command::new("hyprctl")
        .arg("eval")
        .arg(eval)
        .output()
    {
        eprintln!("Failed to restore the window geometry: {e}");
    }
}

fn remember_compositor_geometry(
    state: &std::rc::Rc<std::cell::RefCell<Option<config_setup::WindowGeometry>>>,
    geometry: config_setup::WindowGeometry,
) {
    if state.borrow().as_ref() == Some(&geometry) {
        return;
    }
    *state.borrow_mut() = Some(geometry.clone());
    if let Err(e) = config_setup::remember_window_geometry(geometry) {
        eprintln!("Failed to save the window geometry: {e}");
    }
}

/// Answers other launches over the instance socket: brings the window
/// forward and navigates to the requested page.
fn serve_open_requests(listener: std::os::unix::net::UnixListener, cx: &mut App) {
    let listener = std::sync::Arc::new(listener);
    cx.spawn(async move |cx| {
        loop {
            let accepting = listener.clone();
            let request = match cx
                .background_spawn(async move { instance::accept(&accepting) })
                .await
            {
                instance::Accepted::Request(request) => request,
                // A peer that sent nothing usable must not stop the server,
                // or every later launch opens another window.
                instance::Accepted::Rejected => continue,
                instance::Accepted::Gone => break,
            };
            // A stop is answered without the window coming forward: the
            // bar widget and `flow stop` ask for one.
            if let Some(id) = request.stop {
                omarchist::system::flows::running::stop_local(&id);
                continue;
            }
            let settings = request.view.as_deref() == Some("settings");
            let page = match (request.view.as_deref(), request.theme) {
                (Some("themes"), Some(theme)) => Some(ActivePage::ThemeEdit(theme)),
                (Some(view), _) => ActivePage::from_view_name(view),
                (None, _) => None,
            };
            cx.update(|cx| {
                if let Some(page) = page {
                    app_events::emit(cx, AppEvent::Navigate(page));
                }
                if settings {
                    app_events::emit(cx, AppEvent::OpenSettings);
                }
                for window in cx.windows() {
                    let _ = window.update(cx, |_, window, _| window.activate_window());
                }
            });
        }
    })
    .detach();
}

fn load_custom_fonts(cx: &mut App) {
    let font_data = match cx
        .asset_source()
        .load("fonts/JetBrainsMonoNerdFontMono-Regular.ttf")
    {
        Ok(Some(data)) => data,
        Ok(None) => {
            eprintln!("Font file not found in assets");
            return;
        }
        Err(err) => {
            eprintln!("Failed to load font: {}", err);
            return;
        }
    };

    if let Err(err) = cx.text_system().add_fonts(vec![font_data]) {
        eprintln!("Failed to add font: {}", err);
    }
}

fn main() -> ExitCode {
    let cli_args = CliArgs::parse_args();

    // Subcommands such as `omarchist flow run` never open the window.
    if let Some(command) = &cli_args.command {
        return omarchist::cli::run_command(command);
    }

    // A running window takes the request instead of a second window opening.
    let request = instance::OpenRequest {
        stop: None,
        view: cli_args.view.map(|view| view.name().to_string()),
        theme: cli_args.theme.clone(),
    };
    if instance::forward(&request) {
        return ExitCode::SUCCESS;
    }
    // Own the socket before the window exists, so two launches in the same
    // instant cannot both open a window: the one that loses the bind hands
    // its request to the winner.
    let listener = match instance::listen() {
        instance::Listen::Bound(listener) => Some(listener),
        instance::Listen::Taken => {
            if instance::forward(&request) {
                return ExitCode::SUCCESS;
            }
            None
        }
        instance::Listen::Unavailable => None,
    };

    let app = gpui_platform::application().with_assets(CombinedAssets::new());

    app.run(move |cx| {
        if let Err(e) = config_setup::ensure_config() {
            eprintln!("Failed to initialize config: {}", e);
        }
        let settings = config_setup::read_settings().unwrap_or_else(|e| {
            eprintln!("Failed to read settings: {e}");
            config_setup::SettingsSchema {
                version: String::new(),
                settings: config_setup::SettingsConfig::default(),
                metadata: config_setup::Metadata::default(),
            }
        });
        let initial_page = cli_args_to_active_page(&cli_args, &settings);
        let restore_geometry = restored_window_geometry(&settings.metadata, cx);
        let window_bounds = saved_window_bounds(restore_geometry.as_ref());

        // On anything but Quattro the Hyprland hook and the bar plugin
        // would only damage a config they do not understand; the window
        // opens and says so instead.
        let quattro = omarchy_paths::is_quattro_installed();
        if quattro {
            match hypr_setup::ensure_hypr_source() {
                Ok(true) => println!("Added the omarchist require line to hyprland.lua"),
                Ok(false) => {}
                Err(e) => eprintln!("Failed to set up Hyprland config: {}", e),
            }
        }

        cx.set_global(AppEvents::default());
        // Drained with the first frame, once the window's dialog layer exists.
        if cli_args.view == Some(ViewOption::Settings) {
            app_events::emit(cx, AppEvent::OpenSettings);
        }
        if let Some(listener) = listener {
            serve_open_requests(listener, cx);
        }
        // The bar's layout says whether the widget is on, whatever the
        // setting last recorded (`omarchy bar` changes the layout too).
        if quattro && omarchist::system::bar_widget::is_enabled() {
            cx.spawn(async move |cx| {
                let refreshed = cx
                    .background_spawn(async { omarchist::system::bar_widget::ensure_current() })
                    .await;
                match refreshed {
                    Ok(Some(version)) => omarchist::ui::app_events::emit_async(
                        cx,
                        AppEvent::Success(format!("Bar widget updated to {version}")),
                    ),
                    Ok(None) => {}
                    Err(e) => omarchist::ui::app_events::emit_async(
                        cx,
                        AppEvent::Error(format!("Could not refresh the bar widget: {e}")),
                    ),
                }
            })
            .detach();
        }
        // Launcher entries, startup hooks and the automations service name
        // the binary; keep them pointing at this one.
        std::thread::spawn(|| {
            if let Ok(flows) = omarchist::system::flows::store::load_flows()
                && let Err(e) = omarchist::system::flows::launcher::refresh_all(&flows)
            {
                eprintln!("Failed to refresh the flow launcher entries: {e}");
            }
            if let Err(e) = omarchist::system::flows::service::refresh() {
                eprintln!("Failed to refresh the automations service: {e}");
            }
            let focus_on_click =
                omarchist::system::config::config_setup::settings().focus_on_notification_click;
            if let Err(e) = omarchist::system::notification_focus::refresh(focus_on_click) {
                eprintln!("Failed to refresh the notification focus service: {e}");
            }
        });
        gpui_component::init(cx);
        omarchist::ui::toasts::install(cx);
        load_custom_fonts(cx);
        ui_theme_watcher::apply_ui_theme(cx);
        ui_theme_watcher::spawn_ui_theme_watcher(cx);

        // The menu's light/dark switch is the "Look" in Settings; the
        // page re-reads the file when shown, so the two never disagree.
        cx.on_action(|_: &app_menu::SwitchToLight, cx: &mut App| {
            set_theme_mode("light", cx);
        });
        cx.on_action(|_: &app_menu::SwitchToDark, cx: &mut App| {
            set_theme_mode("dark", cx);
        });
        cx.on_action(|_: &app_menu::FollowOmarchy, cx: &mut App| {
            set_theme_mode("omarchy", cx);
        });
        cx.on_action(|_: &app_menu::Quit, cx: &mut App| {
            cx.quit();
        });
        cx.on_action(|action: &app_menu::SelectFont, cx: &mut App| {
            let font_size_str = match action.0 {
                14 => "small",
                16 => "medium",
                18 => "large",
                _ => "medium",
            };
            if let Err(e) = config_setup::update_font_size(font_size_str) {
                eprintln!("Failed to save font size setting: {}", e);
            }
            ui_theme_watcher::apply_font_size(cx);
            cx.refresh_windows();
        });
        cx.on_action(|_: &app_menu::ToggleSidebar, cx: &mut App| {
            app_events::emit(cx, AppEvent::ToggleSidebar);
        });

        // Never leave Hyprland stuck in the keystroke-recording submap: a
        // previous instance may have died while recording, a panic must
        // leave it before the abort, and quitting leaves it too. The
        // socket is removed on quit so the next launch opens its own window.
        omarchist::system::keybinds::submap::install_panic_hook();
        std::thread::spawn(omarchist::system::keybinds::submap::reset_on_startup);
        let remembered_window_geometry = std::rc::Rc::new(std::cell::RefCell::new(
            None::<config_setup::WindowGeometry>,
        ));
        let quit_window_geometry = remembered_window_geometry.clone();
        cx.on_app_quit(move |_cx| {
            let geometry = quit_window_geometry.borrow().clone();
            if let Some(geometry) = geometry
                && let Err(e) = config_setup::remember_window_geometry(geometry)
            {
                eprintln!("Failed to save the window geometry: {e}");
            }
            omarchist::system::keybinds::submap::leave_recording_submap();
            instance::remove_socket();
            async {}
        })
        .detach();

        // Every app shortcut comes from the shortcuts table.
        cx.bind_keys(omarchist::ui::shortcuts::key_bindings());

        let observed_window_geometry = remembered_window_geometry.clone();
        cx.spawn(async move |cx| {
            let app_id = std::env::var("OMARCHIST_APP_ID").unwrap_or_else(|_| "omarchist".into());
            let window_options = WindowOptions {
                window_bounds,
                titlebar: Some(TitleBar::title_bar_options()),
                focus: true,
                show: true,
                // The headless test harness runs a second, sandboxed
                // instance under a class of its own, so its window rules
                // and keys never reach the user's window.
                app_id: Some(app_id.clone()),
                ..Default::default()
            };
            let window_handle = cx.open_window(window_options, |window, cx| {
                let title_bar = cx.new(MainTitleBar::new);
                OmarchyUpdates::start_periodic(title_bar.read(cx).updates().clone(), cx);
                let main_view =
                    cx.new(|cx| MainWindowView::new(title_bar, initial_page.clone(), window, cx));
                // Background loops start here, never in a view, so a
                // headless test window has none.
                main_view.update(cx, |view, cx| {
                    view.watch_runs(cx);
                    view.watch_settings(window, cx);

                    let observer_geometry = observed_window_geometry.clone();
                    let bounds_app_id = app_id.clone();
                    let persist_pending = std::rc::Rc::new(std::cell::Cell::new(false));
                    cx.observe_window_bounds(window, move |_, _window, cx| {
                        if persist_pending.replace(true) {
                            return;
                        }
                        let observer_geometry = observer_geometry.clone();
                        let persist_pending = persist_pending.clone();
                        let app_id = bounds_app_id.clone();
                        cx.spawn(async move |_view, cx| {
                            smol::Timer::after(std::time::Duration::from_millis(500)).await;
                            let geometry = cx
                                .background_spawn(
                                    async move { compositor_window_geometry(&app_id) },
                                )
                                .await;
                            persist_pending.set(false);
                            if let Some(geometry) = geometry {
                                remember_compositor_geometry(&observer_geometry, geometry);
                            }
                        })
                        .detach();
                    })
                    .detach();

                    let periodic_geometry = observed_window_geometry.clone();
                    let periodic_app_id = app_id.clone();
                    cx.spawn(async move |_view, cx| {
                        loop {
                            smol::Timer::after(std::time::Duration::from_secs(2)).await;
                            let geometry = cx
                                .background_spawn({
                                    let app_id = periodic_app_id.clone();
                                    async move { compositor_window_geometry(&app_id) }
                                })
                                .await;
                            if let Some(geometry) = geometry {
                                remember_compositor_geometry(&periodic_geometry, geometry);
                            }
                        }
                    })
                    .detach();
                });
                cx.new(|cx| Root::new(main_view, window, cx))
            })?;

            window_handle.update(cx, |_view, window, _cx| {
                window.activate_window();
            })?;

            if let Some(geometry) = restore_geometry.filter(|geometry| geometry.is_valid()) {
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(600));
                    restore_compositor_geometry(&app_id, &geometry);
                });
            }

            Ok::<_, anyhow::Error>(())
        })
        .detach();
    });
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compositor_client_geometry_records_the_live_rect_and_mode() {
        let client = serde_json::json!({
            "at": [100, 100],
            "size": [900, 600],
            "fullscreen": 1,
            "floating": true
        });
        assert_eq!(
            client_window_geometry(&client),
            Some(config_setup::WindowGeometry {
                mode: "maximized".into(),
                floating: true,
                x: 100.0,
                y: 100.0,
                width: 900.0,
                height: 600.0,
            })
        );
    }

    #[test]
    fn saved_bounds_are_clamped_back_onto_a_changed_display() {
        let saved = Bounds::new(point(px(5000.0), px(-400.0)), size(px(2400.0), px(1400.0)));
        let visible = Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0)));
        let fitted = fit_saved_bounds(saved, visible);

        assert_eq!(fitted.size.width.as_f32(), 1920.0);
        assert_eq!(fitted.size.height.as_f32(), 1080.0);
        assert_eq!(fitted.origin.x.as_f32(), 0.0);
        assert_eq!(fitted.origin.y.as_f32(), 0.0);
    }
}

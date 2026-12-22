//! The Export settings… and Import settings… prompts (`system::backup`).
use gpui::*;

use crate::system::backup::{self, Backup};
use crate::ui::dialogs::confirm_dialog::{ConfirmDialog, open_confirm_dialog};
use crate::ui::notify;

/// Asks where to save a backup, starting in Downloads, then writes it.
pub fn export_backup<V: 'static>(window: &mut Window, cx: &mut Context<V>) {
    let dir = dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_default();
    let receiver = cx.prompt_for_new_path(&dir, Some(&backup::export_file_name()));
    cx.spawn_in(window, async move |this, cx| {
        if let Ok(Ok(Some(path))) = receiver.await {
            let target = path.clone();
            let written = cx
                .background_spawn(async move { backup::export_to(&target) })
                .await;
            this.update_in(cx, |_, window, cx| match written {
                Ok(b) => notify::success(
                    window,
                    format!("Exported {} files to {}", b.files.len(), path.display()),
                    cx,
                ),
                Err(e) => notify::error(window, format!("Could not export: {e}"), cx),
            })
            .ok();
        }
    })
    .detach();
}

/// Asks for a backup, checks it, and imports it once confirmed.
pub fn import_backup_from_dialog<V: 'static>(window: &mut Window, cx: &mut Context<V>) {
    let receiver = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("Import".into()),
    });
    cx.spawn_in(window, async move |this, cx| {
        let Ok(Ok(Some(paths))) = receiver.await else {
            return;
        };
        let Some(path) = paths.into_iter().next() else {
            return;
        };
        let read = cx
            .background_spawn(async move { backup::read(&path) })
            .await;
        this.update_in(cx, |_, window, cx| match read {
            Ok(b) => confirm_import(b, window, cx),
            Err(e) => notify::error(window, format!("Could not import: {e}"), cx),
        })
        .ok();
    })
    .detach();
}

fn confirm_import(backup: Backup, window: &mut Window, cx: &mut App) {
    let flows = backup
        .files
        .keys()
        .filter(|p| p.starts_with("flows/"))
        .count();
    let message = format!(
        "Your settings, Hyprland settings and keybinds are replaced with the backup's, \
         and its {flows} flows are added or replaced. The current files are saved to \
         ~/.config/omarchist/backups first."
    );
    open_confirm_dialog(
        ConfirmDialog {
            title: "Import this backup?",
            message,
            confirm_label: "Import",
            danger: true,
        },
        move |window, cx| {
            let backup = backup.clone();
            window
                .spawn(cx, async move |cx| {
                    let result = cx
                        .background_spawn(async move { backup::import(&backup) })
                        .await;
                    cx.update(|window, cx| {
                        match result {
                            Ok(report) => match report.hyprland_errors {
                                Some(errors) => notify::warning(
                                    window,
                                    format!(
                                        "Imported {} files; Hyprland reported: {errors}",
                                        report.files
                                    ),
                                    cx,
                                ),
                                None => notify::success(
                                    window,
                                    format!(
                                        "Imported {} files. The previous ones are in {}",
                                        report.files,
                                        report.previous.display()
                                    ),
                                    cx,
                                ),
                            },
                            Err(e) => notify::error(window, format!("Could not import: {e}"), cx),
                        }
                        window.dispatch_action(Box::new(crate::ui::focus::ReloadPage), cx);
                    })
                    .ok();
                })
                .detach();
        },
        window,
        cx,
    );
}

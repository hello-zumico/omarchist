//! The Omarchy plugin marketplace: catalog entries grouped by category,
//! with the shell's installed state overlaid and actions delegated to
//! Omarchy's own plugin commands.
use std::collections::{BTreeMap, HashMap, HashSet};

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_component::{
    ActiveTheme, Disableable, Icon, Sizable,
    button::Button,
    button::ButtonVariants,
    h_flex,
    input::{InputEvent, InputState},
    tag::Tag,
    v_flex,
};

use crate::system::plugin_marketplace::{
    InstalledPlugin, MarketplacePlugin, fetch_catalog, installed_plugins,
};
use crate::ui::dialogs::confirm_dialog::{ConfirmDialog, open_confirm_dialog};
use crate::ui::focus;
use crate::ui::heading;
use crate::ui::notify;
use crate::ui::palette::{self, Area};
use crate::ui::text::{folds, selectable, title_case};
use crate::ui::toolbar;

const KEY_CONTEXT: &str = "PluginsPage";
const SEARCH_CONTEXT: &str = "PluginsSearch";
const FILTERS_CONTEXT: &str = "PluginsFilters";
const PAGE_WIDTH: f32 = 1400.;
/// A category starts with this many cards; its button shows the rest.
const DEFAULT_CATEGORY_LIMIT: usize = 12;
const SEARCH_CATEGORY_LIMIT: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PluginFilter {
    All,
    Installed,
}

impl PluginFilter {
    const ALL: [PluginFilter; 2] = [PluginFilter::All, PluginFilter::Installed];

    fn label(self) -> &'static str {
        match self {
            PluginFilter::All => "All",
            PluginFilter::Installed => "Installed",
        }
    }

    fn accepts(
        self,
        plugin: &MarketplacePlugin,
        installed: &HashMap<String, InstalledPlugin>,
    ) -> bool {
        match self {
            PluginFilter::All => true,
            PluginFilter::Installed => installed.contains_key(&plugin.id),
        }
    }
}

/// Whether a plugin matches the loosely normalized search text.
fn plugin_matches(plugin: &MarketplacePlugin, query: &str) -> bool {
    let query = folds(query);
    if query.is_empty() {
        return true;
    }
    [
        folds(&plugin.id),
        folds(&plugin.name),
        folds(&plugin.description),
        folds(&plugin.author),
        folds(&plugin.category),
    ]
    .into_iter()
    .chain(plugin.tags.iter().map(|tag| folds(tag)))
    .any(|value| value.contains(&query))
}

/// Makes installed third-party plugins that are absent from the catalog
/// visible, with their installed/enabled state and a guarded remove action.
fn local_marketplace_plugins(
    installed: &HashMap<String, InstalledPlugin>,
    catalog: &[MarketplacePlugin],
) -> Vec<MarketplacePlugin> {
    installed
        .values()
        .filter(|plugin| !plugin.first_party && !catalog.iter().any(|entry| entry.id == plugin.id))
        .map(|plugin| MarketplacePlugin {
            id: plugin.id.clone(),
            name: if plugin.name.is_empty() {
                plugin.id.clone()
            } else {
                plugin.name.clone()
            },
            description: "Installed on this Omarchy system; it is not in the marketplace catalog."
                .to_string(),
            author: "Local install".to_string(),
            version: String::new(),
            category: "Installed locally".to_string(),
            kind: "Plugin".to_string(),
            status: String::new(),
            repo: String::new(),
            tags: Vec::new(),
            installable: false,
            install_command: String::new(),
            install_note: "This plugin is not in the marketplace catalog".to_string(),
            stars: None,
        })
        .collect()
}

pub mod plugins_nav {
    gpui::actions!(
        plugins_page,
        [FocusSearch, ClearSearch, FilterPrev, FilterNext]
    );

    #[derive(gpui::Action, Clone, PartialEq, Eq, Debug)]
    #[action(namespace = plugins_page, no_json)]
    pub struct SetFilter(pub usize);
}

/// The Plugins page, loaded lazily by `MainWindowView`.
pub struct PluginsPage {
    plugins: Vec<MarketplacePlugin>,
    local_plugins: Vec<MarketplacePlugin>,
    installed: HashMap<String, InstalledPlugin>,
    query: String,
    filter: PluginFilter,
    loading: bool,
    loaded: bool,
    error: Option<String>,
    busy: HashSet<String>,
    expanded: HashSet<String>,
    search: Entity<InputState>,
    /// The filter strip is one tab stop; left/right cycle the filter.
    filters_focus: FocusHandle,
    pub focus_handle: FocusHandle,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl PluginsPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search plugins"));
        let subscriptions =
            vec![
                cx.subscribe(&search, |this: &mut Self, input, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.query = input.read(cx).value().to_string();
                        this.expanded.clear();
                        this.scroll.set_offset(point(px(0.), px(0.)));
                        cx.notify();
                    }
                }),
            ];

        let mut page = Self {
            plugins: Vec::new(),
            local_plugins: Vec::new(),
            installed: HashMap::new(),
            query: String::new(),
            filter: PluginFilter::All,
            loading: false,
            loaded: false,
            error: None,
            busy: HashSet::new(),
            expanded: HashSet::new(),
            search,
            filters_focus: cx.focus_handle(),
            focus_handle: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        page.refresh(window, cx);
        page
    }

    /// Focuses the page's first control.
    pub fn focus_entry(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |input, cx| input.focus(window, cx));
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.read(cx).value().is_empty() {
            focus::focus_first_in(&self.focus_handle, window, cx);
            return;
        }
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    /// Reloads both the public catalog and Omarchy's installed state.
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        self.error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let (catalog, installed) = cx
                .background_spawn(async { (fetch_catalog(), installed_plugins()) })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.loading = false;
                match catalog {
                    Ok(plugins) => {
                        this.plugins = plugins;
                        this.loaded = true;
                        this.error = None;
                    }
                    Err(e) => {
                        this.loaded = false;
                        this.error = Some(e.to_string());
                    }
                }
                match installed {
                    Ok(installed) => this.set_installed(installed, cx),
                    Err(e) => notify::error(
                        window,
                        format!("Could not read the installed plugins: {e}"),
                        cx,
                    ),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn set_installed(
        &mut self,
        installed: HashMap<String, InstalledPlugin>,
        cx: &mut Context<Self>,
    ) {
        self.local_plugins = local_marketplace_plugins(&installed, &self.plugins);
        self.installed = installed;
        cx.notify();
    }

    fn set_filter(&mut self, filter: PluginFilter, cx: &mut Context<Self>) {
        if self.filter == filter {
            return;
        }
        self.filter = filter;
        self.expanded.clear();
        self.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn cycle_filter(&mut self, direction: isize, cx: &mut Context<Self>) {
        let index = PluginFilter::ALL
            .iter()
            .position(|filter| *filter == self.filter)
            .unwrap_or(0) as isize;
        let next = index.rem_euclid(PluginFilter::ALL.len() as isize) + direction;
        self.set_filter(
            PluginFilter::ALL[next.rem_euclid(PluginFilter::ALL.len() as isize) as usize],
            cx,
        );
    }

    fn installed_count(&self) -> usize {
        self.plugins
            .iter()
            .chain(&self.local_plugins)
            .filter(|plugin| self.installed.contains_key(&plugin.id))
            .count()
    }

    fn matches(&self, plugin: &MarketplacePlugin, query: &str) -> bool {
        self.filter.accepts(plugin, &self.installed) && plugin_matches(plugin, query)
    }

    fn categories(&self) -> BTreeMap<String, Vec<&MarketplacePlugin>> {
        let query = self.query.trim();
        let mut categories: BTreeMap<String, Vec<&MarketplacePlugin>> = BTreeMap::new();
        for plugin in self.plugins.iter().chain(&self.local_plugins) {
            if self.matches(plugin, query) {
                categories
                    .entry(plugin.category.clone())
                    .or_default()
                    .push(plugin);
            }
        }

        for plugins in categories.values_mut() {
            plugins.sort_by(|a, b| {
                self.installed
                    .contains_key(&b.id)
                    .cmp(&self.installed.contains_key(&a.id))
                    .then_with(|| b.stars.unwrap_or(0).cmp(&a.stars.unwrap_or(0)))
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
        }
        categories
    }

    fn confirm_install(
        &mut self,
        plugin: MarketplacePlugin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if plugin.install_url().is_none() || self.busy.contains(&plugin.id) {
            return;
        }
        let name = plugin.name.clone();
        let url = plugin
            .install_url()
            .map(str::to_owned)
            .unwrap_or_else(|| plugin.repo.clone());
        let view = cx.entity();
        open_confirm_dialog(
            ConfirmDialog {
                title: "Install this plugin?",
                message: format!(
                    "\"{name}\" will be cloned from {url}\n\nPlugins run unsandboxed in \
                     omarchy-shell with your user permissions. Install it only if you trust \
                     its source."
                ),
                confirm_label: "Install",
                danger: false,
            },
            move |window, cx| {
                view.update(cx, |this: &mut Self, cx| {
                    this.install(plugin.clone(), window, cx);
                });
            },
            window,
            cx,
        );
    }

    fn install(&mut self, plugin: MarketplacePlugin, window: &mut Window, cx: &mut Context<Self>) {
        if plugin.install_url().is_none() || self.busy.contains(&plugin.id) {
            return;
        }
        self.busy.insert(plugin.id.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let action = plugin.clone();
            let requested = action.clone();
            let (result, installed) = cx
                .background_spawn(async move {
                    (
                        crate::system::plugin_marketplace::install(&requested),
                        installed_plugins(),
                    )
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.busy.remove(&action.id);
                match installed {
                    Ok(installed) => this.set_installed(installed, cx),
                    Err(e) => notify::error(
                        window,
                        format!("Could not refresh the installed plugins: {e}"),
                        cx,
                    ),
                }
                match result {
                    Ok(()) => notify::success(window, format!("Installed '{}'", action.name), cx),
                    Err(e) => notify::error(
                        window,
                        format!("Could not install '{}': {e}", action.name),
                        cx,
                    ),
                }
            })
            .ok();
        })
        .detach();
    }

    fn confirm_uninstall(
        &mut self,
        plugin: MarketplacePlugin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.contains(&plugin.id) {
            return;
        }
        let name = plugin.name.clone();
        let view = cx.entity();
        open_confirm_dialog(
            ConfirmDialog {
                title: "Remove this plugin?",
                message: format!(
                    "Remove \"{name}\" from Omarchy? Its files will be deleted through \
                     `omarchy plugin remove`. This cannot be undone."
                ),
                confirm_label: "Remove",
                danger: true,
            },
            move |window, cx| {
                view.update(cx, |this: &mut Self, cx| {
                    this.uninstall(plugin.clone(), window, cx);
                });
            },
            window,
            cx,
        );
    }

    fn uninstall(
        &mut self,
        plugin: MarketplacePlugin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy.insert(plugin.id.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let action = plugin.clone();
            let requested_id = action.id.clone();
            let (result, installed) = cx
                .background_spawn(async move {
                    (
                        crate::system::plugin_marketplace::uninstall(&requested_id),
                        installed_plugins(),
                    )
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.busy.remove(&action.id);
                match installed {
                    Ok(installed) => this.set_installed(installed, cx),
                    Err(e) => notify::error(
                        window,
                        format!("Could not refresh the installed plugins: {e}"),
                        cx,
                    ),
                }
                match result {
                    Ok(()) => notify::success(window, format!("Removed '{}'", action.name), cx),
                    Err(e) => notify::error(
                        window,
                        format!("Could not remove '{}': {e}", action.name),
                        cx,
                    ),
                }
            })
            .ok();
        })
        .detach();
    }

    fn render_filters(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.filters_focus.is_focused(window);
        let ring = focus::focus_border(focused, cx.theme().transparent, cx);
        let installed_count = self.installed_count();
        h_flex()
            .id("plugin-filters")
            .key_context(FILTERS_CONTEXT)
            .track_focus(&self.filters_focus)
            .on_action(cx.listener(|this, _: &plugins_nav::FilterPrev, _, cx| {
                this.cycle_filter(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &plugins_nav::FilterNext, _, cx| {
                this.cycle_filter(1, cx);
            }))
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(ring)
            .p_0p5()
            .gap_1()
            .flex_wrap()
            .children(PluginFilter::ALL.iter().enumerate().map(|(ix, &filter)| {
                let label = match filter {
                    PluginFilter::Installed => format!("{} ({installed_count})", filter.label()),
                    PluginFilter::All => filter.label().to_string(),
                };
                let button = Button::new(("plugin-filter", ix))
                    .label(label)
                    .small()
                    .tab_stop(false)
                    .cursor_pointer();
                let button = if self.filter == filter {
                    button.primary()
                } else {
                    button.ghost()
                };
                button.on_click(cx.listener(move |this, _, _, cx| {
                    this.set_filter(filter, cx);
                }))
            }))
    }

    fn render_card(
        &self,
        plugin: MarketplacePlugin,
        index: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let accent = Area::Omarchy.accent(cx);
        let installed = self.installed.get(&plugin.id);
        let first_party = installed.is_some_and(|plugin| plugin.first_party);
        let busy = self.busy.contains(&plugin.id);
        let plugin_for_repo = plugin.clone();
        let plugin_for_action = plugin.clone();

        let action = if first_party {
            Button::new(("plugin-builtin", index))
                .outline()
                .small()
                .label("Built in")
                .disabled(true)
                .tooltip("Managed by Omarchy")
        } else if installed.is_some() {
            Button::new(("plugin-uninstall", index))
                .danger()
                .small()
                .icon(Icon::new(Icon::empty()).path("icons/trash.svg"))
                .label(if busy { "Removing…" } else { "Uninstall" })
                .disabled(busy)
                .tooltip(if busy {
                    "Removal is running"
                } else {
                    "Remove the installed plugin"
                })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.confirm_uninstall(plugin_for_action.clone(), window, cx)
                }))
        } else {
            Button::new(("plugin-install", index))
                .primary()
                .small()
                .loading(busy)
                .icon(Icon::new(Icon::empty()).path("icons/download.svg"))
                .label(if busy { "Installing…" } else { "Install" })
                .disabled(busy || plugin_for_action.install_url().is_none())
                .tooltip(if plugin_for_action.install_url().is_some() {
                    "Install and enable through omarchy plugin add"
                } else if plugin_for_action.install_note.is_empty() {
                    "This listing cannot be installed automatically"
                } else {
                    plugin_for_action.install_note.as_str()
                })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.confirm_install(plugin_for_action.clone(), window, cx)
                }))
        };

        v_flex()
            .id(("plugin-card", index))
            .w_full()
            .min_h(px(190.))
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .bg(theme.background)
            .p_3()
            .gap_3()
            .child(
                h_flex()
                    .gap_3()
                    .items_start()
                    .w_full()
                    .child(palette::tile(
                        Icon::new(Icon::empty()).path("icons/plug.svg"),
                        accent,
                        px(38.),
                        cx,
                    ))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_sm()
                                            .child(selectable(
                                                ("plugin-name", index),
                                                title_case(&plugin.name),
                                            )),
                                    )
                                    .children(if installed.is_some() {
                                        Some(Tag::success().small().child("Installed"))
                                    } else {
                                        None
                                    })
                                    .children(
                                        installed
                                            .is_some_and(|plugin| plugin.enabled)
                                            .then(|| Tag::primary().small().child("Enabled")),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .flex_wrap()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(selectable(
                                        ("plugin-author", index),
                                        format!("by {}", plugin.author),
                                    ))
                                    .child("·")
                                    .child(selectable(("plugin-kind", index), plugin.kind.clone()))
                                    .when_some(plugin.stars, |this, stars| {
                                        this.child("·")
                                            .child(
                                                Icon::new(Icon::empty())
                                                    .path("icons/star.svg")
                                                    .size_3(),
                                            )
                                            .child(selectable(
                                                ("plugin-stars", index),
                                                stars.to_string(),
                                            ))
                                    }),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .flex_wrap()
                                    .child(Tag::secondary().small().child(plugin.category.clone()))
                                    .children(
                                        plugin
                                            .tags
                                            .iter()
                                            .take(3)
                                            .map(|tag| Tag::secondary().small().child(tag.clone())),
                                    )
                                    .when(!plugin.status.is_empty(), |this| {
                                        this.child(
                                            Tag::warning().small().child(plugin.status.clone()),
                                        )
                                    }),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .whitespace_normal()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .min_h(rems(3.0))
                    .line_clamp(3)
                    .text_ellipsis()
                    .child(selectable(
                        ("plugin-description", index),
                        if plugin.description.is_empty() {
                            "No description provided.".to_string()
                        } else {
                            plugin.description.clone()
                        },
                    )),
            )
            .child(div().flex_1())
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .justify_end()
                    .flex_wrap()
                    .child(
                        Button::new(("plugin-github", index))
                            .outline()
                            .small()
                            .icon(Icon::new(Icon::empty()).path("icons/link.svg"))
                            .label("GitHub")
                            .disabled(!plugin_for_repo.repo.starts_with("https://"))
                            .tooltip(if plugin_for_repo.repo.starts_with("https://") {
                                "Open the plugin repository"
                            } else {
                                "No repository is listed"
                            })
                            .cursor_pointer()
                            .on_click(move |_, _, cx| {
                                cx.open_url(&plugin_for_repo.repo);
                            }),
                    )
                    .child(action),
            )
            .into_any_element()
    }

    fn render_grid(
        &self,
        plugins: &[&MarketplacePlugin],
        columns: usize,
        offset: usize,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let columns = columns.max(1);
        let mut rows = Vec::new();
        for (row_index, row_plugins) in plugins.chunks(columns).enumerate() {
            let mut row = h_flex().w_full().gap_4().items_stretch();
            for (column, plugin) in row_plugins.iter().enumerate() {
                let index = offset + row_index * columns + column;
                row = row.child(div().flex_1().min_w_0().child(self.render_card(
                    (*plugin).clone(),
                    index,
                    cx,
                )));
            }
            for _ in row_plugins.len()..columns {
                row = row.child(div().flex_1());
            }
            rows.push(row.into_any_element());
        }
        rows
    }
}

impl Render for PluginsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let width = window.viewport_size().width.min(px(PAGE_WIDTH));
        let columns = if width < px(640.) {
            1
        } else if width < px(1024.) {
            2
        } else {
            3
        };
        let categories = self.categories();
        let limit = if self.query.trim().is_empty() {
            DEFAULT_CATEGORY_LIMIT
        } else {
            SEARCH_CATEGORY_LIMIT
        };
        let mut offset = 0;
        let mut sections = Vec::new();
        for (section_index, (category, plugins)) in categories.iter().enumerate() {
            let shown_count = if self.expanded.contains(category) {
                plugins.len()
            } else {
                plugins.len().min(limit)
            };
            let shown = &plugins[..shown_count];
            let cards = self.render_grid(shown, columns, offset, cx);
            offset += shown.len();
            let category = category.clone();
            let remaining = plugins.len().saturating_sub(shown_count);
            sections.push(
                v_flex()
                    .w_full()
                    .gap_3()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(palette::dot(Area::Omarchy.accent(cx)))
                            .child(heading::section(category.clone(), cx))
                            .child(div().text_xs().text_color(muted).child(selectable(
                                ("plugin-category-count", section_index),
                                format!("{}", plugins.len()),
                            ))),
                    )
                    .children(cards)
                    .when(remaining > 0, |this| {
                        this.child(
                            Button::new(("plugin-show-more", section_index))
                                .ghost()
                                .small()
                                .label(format!("Show all {} in {category}", plugins.len()))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.expanded.insert(category.clone());
                                    cx.notify();
                                })),
                        )
                    })
                    .into_any_element(),
            );
        }

        v_flex()
            .id("plugins-page")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .items_center()
            .on_action(
                cx.listener(|this, _: &plugins_nav::FocusSearch, window, cx| {
                    this.focus_entry(window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &plugins_nav::ClearSearch, window, cx| {
                    this.clear_search(window, cx);
                }),
            )
            .on_action(cx.listener(
                |this, action: &plugins_nav::SetFilter, _, cx| {
                    if let Some(filter) = PluginFilter::ALL.get(action.0).copied() {
                        this.set_filter(filter, cx);
                    }
                },
            ))
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(PAGE_WIDTH))
                    .flex_1()
                    .min_h_0()
                    .gap_4()
                    .child(
                        toolbar::bar()
                            .child(toolbar::title("Plugins"))
                            .child(
                                div()
                                    .key_context(SEARCH_CONTEXT)
                                    .on_action(cx.listener(
                                        |this, _: &plugins_nav::ClearSearch, window, cx| {
                                            this.clear_search(window, cx)
                                        },
                                    ))
                                    .w(px(toolbar::SEARCH_WIDTH))
                                    .max_w_full()
                                    .child(
                                        toolbar::search_input(&self.search).id("plugins-search"),
                                    ),
                            )
                            .child(toolbar::spacer())
                            .child(self.render_filters(window, cx))
                            .child(
                                Button::new("plugins-reload")
                                    .ghost()
                                    .small()
                                    .loading(self.loading)
                                    .icon(Icon::new(Icon::empty()).path("icons/refresh-cw.svg"))
                                    .tooltip_with_action("Reload", &focus::ReloadPage, None)
                                    .cursor_pointer()
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.refresh(window, cx)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("plugins-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(
                                focus::scroll_area(&self.scroll).child(
                                    v_flex()
                                        .w_full()
                                        .pb_8()
                                        .gap_8()
                                        .when(self.loading && !self.loaded, |this| {
                                            this.child(div().text_sm().text_color(muted).child(
                                                selectable(
                                                    "plugins-loading",
                                                    "Opening the Omarchy plugin marketplace…",
                                                ),
                                            ))
                                        })
                                        .when(
                                            !self.loading && self.loaded && categories.is_empty(),
                                            |this| {
                                                this.child(div().text_sm().text_color(muted).child(
                                                    selectable(
                                                        "plugins-empty",
                                                        if self.query.trim().is_empty() {
                                                            "No plugins found"
                                                        } else {
                                                            "No plugins match the search"
                                                        },
                                                    ),
                                                ))
                                            },
                                        )
                                        .when(!self.loading && !self.loaded, |this| {
                                            this.child(
                                                v_flex()
                                                    .id("plugins-unreachable")
                                                    .gap_3()
                                                    .items_start()
                                                    .child(
                                                        div().text_sm().text_color(muted).child(
                                                            selectable(
                                                                "plugins-error",
                                                                self.error.clone().unwrap_or_else(
                                                                    || {
                                                                        "The marketplace could not be opened"
                                                                            .to_string()
                                                                    },
                                                                ),
                                                            ),
                                                        ),
                                                    )
                                                    .child(
                                                        Button::new("plugins-retry")
                                                            .outline()
                                                            .small()
                                                            .label("Try again")
                                                            .cursor_pointer()
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    this.refresh(window, cx)
                                                                },
                                                            )),
                                                    ),
                                            )
                                        })
                                        .when(self.loaded, |this| {
                                            this.child(
                                                v_flex().w_full().gap_8().children(sections),
                                            )
                                        }),
                                ),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{PluginFilter, local_marketplace_plugins, plugin_matches};
    use crate::system::plugin_marketplace::{InstalledPlugin, MarketplacePlugin};

    fn marketplace(id: &str, name: &str) -> MarketplacePlugin {
        MarketplacePlugin {
            id: id.into(),
            name: name.into(),
            description: "A plugin".into(),
            author: "Someone".into(),
            version: "1.0".into(),
            category: "Widgets".into(),
            kind: "Bar widget".into(),
            status: "Available".into(),
            repo: "https://github.com/someone/plugin".into(),
            tags: vec!["night-light".into()],
            installable: true,
            install_command: format!(
                "omarchy plugin add https://github.com/someone/{id}.git --enable"
            ),
            install_note: String::new(),
            stars: Some(3),
        }
    }

    #[test]
    fn search_matches_names_descriptions_and_tags_without_punctuation() {
        let mut plugin = marketplace("me.night-light", "Night Light");
        assert!(plugin_matches(&plugin, "night light"));
        assert!(plugin_matches(&plugin, "night-light"));
        assert!(plugin_matches(&plugin, "plugin"));
        assert!(plugin_matches(&plugin, "me.night-light"));

        plugin.tags.clear();
        plugin.description = "Dims the screen".into();
        assert!(plugin_matches(&plugin, "screen"));
        assert!(!plugin_matches(&plugin, "audio"));
    }

    #[test]
    fn installed_filter_matches_only_installed_plugins() {
        let installed_plugin = marketplace("me.installed", "Installed");
        let available_plugin = marketplace("me.available", "Available");
        let installed = HashMap::from([(
            installed_plugin.id.clone(),
            InstalledPlugin {
                id: installed_plugin.id.clone(),
                name: installed_plugin.name.clone(),
                enabled: true,
                first_party: false,
            },
        )]);

        assert!(PluginFilter::Installed.accepts(&installed_plugin, &installed));
        assert!(!PluginFilter::Installed.accepts(&available_plugin, &installed));
        assert!(PluginFilter::All.accepts(&available_plugin, &installed));
    }

    #[test]
    fn local_plugins_include_only_installed_third_party_entries() {
        let catalog = vec![marketplace("me.market", "Market")];
        let installed = HashMap::from([
            (
                "omarchy.bar".into(),
                InstalledPlugin {
                    id: "omarchy.bar".into(),
                    name: "Bar".into(),
                    enabled: true,
                    first_party: true,
                },
            ),
            (
                "me.market".into(),
                InstalledPlugin {
                    id: "me.market".into(),
                    name: "Market".into(),
                    enabled: true,
                    first_party: false,
                },
            ),
            (
                "me.local".into(),
                InstalledPlugin {
                    id: "me.local".into(),
                    name: "Local".into(),
                    enabled: true,
                    first_party: false,
                },
            ),
            (
                "zumico.focus-now".into(),
                InstalledPlugin {
                    id: "zumico.focus-now".into(),
                    name: "Focus Now".into(),
                    enabled: true,
                    first_party: false,
                },
            ),
        ]);

        let local = local_marketplace_plugins(&installed, &catalog);
        let ids: Vec<&str> = local.iter().map(|plugin| plugin.id.as_str()).collect();
        assert_eq!(local.len(), 2);
        assert!(ids.contains(&"me.local"));
        assert!(ids.contains(&"zumico.focus-now"));
        assert!(
            local
                .iter()
                .all(|plugin| plugin.category == "Installed locally")
        );
        assert!(local.iter().all(|plugin| plugin.install_url().is_none()));
    }
}

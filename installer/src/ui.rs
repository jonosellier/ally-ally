//! Fullscreen, controller-first installer UI, built on gpui-winui (WinUI 3
//! controls, Mica backdrop, system theme/accent) like the main app.
//! D-pad to move, A to select/toggle, B to go back, LB/RB to scroll the
//! disclaimer. Every page has a bottom button bar with A/B controller
//! glyphs; the buttons are mouse-clickable and drive the same
//! `state.handle_nav` transitions as the controller. Keyboard
//! (arrows/Enter/Esc) works too.

use crate::input::{NavButton, NavEvent};
use crate::install::{self, InstallOptions, ProgressEvent};
use crate::release::{self, Source};
use crate::state::{Action, InstallerState, OptionRow, Page};
use gpui::{
    Bounds, Context, FocusHandle, FontWeight, Hsla, KeyDownEvent, QuitMode, Render, ScrollHandle,
    Task, Window, WindowBounds, WindowOptions, div, point, prelude::*, px, size,
};
use gpui_winui::theme::keys;
use gpui_winui::{
    Button, CheckBox, InfoBar, InfoBarSeverity, ProgressBar, SystemBackdrop, WinUiRoot,
};
use std::path::PathBuf;

/// Colours for the custom divs that remain (cards, steps, header),
/// resolved each frame from the active WinUI theme.
#[derive(Clone, Copy)]
struct Palette {
    text: Hsla,
    muted: Hsla,
    faint: Hsla,
    card: Hsla,
    card_selected: Hsla,
    border: Hsla,
    accent: Hsla,
    panel: Hsla,
    good: Hsla,
}

impl Palette {
    fn resolve(cx: &gpui::App) -> Palette {
        let theme = gpui_winui::active_theme(cx);
        let color = |key| gpui_winui::paint::hsla(theme.color(key));
        Palette {
            text: color(keys::TEXT_FILL_COLOR_PRIMARY),
            muted: color(keys::TEXT_FILL_COLOR_SECONDARY),
            faint: color(keys::TEXT_FILL_COLOR_TERTIARY),
            card: color(keys::CARD_BACKGROUND_FILL_COLOR_DEFAULT),
            card_selected: color(keys::SUBTLE_FILL_COLOR_SECONDARY),
            border: color(keys::CARD_STROKE_COLOR_DEFAULT),
            accent: color(keys::ACCENT_FILL_COLOR_DEFAULT_BRUSH),
            panel: color(keys::LAYER_FILL_COLOR_DEFAULT),
            good: color(keys::SYSTEM_FILL_COLOR_SUCCESS),
        }
    }
}

/// A/B button glyphs for the bottom button bar (assets/buttons; Zacksly
/// CC BY 3.0 — see assets/buttons/ATTRIBUTION.md). ABXY are colored and
/// used as-is, no tinting.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Glyph {
    A,
    B,
}

impl Glyph {
    fn image(self) -> std::sync::Arc<gpui::RenderImage> {
        static CACHE: std::sync::OnceLock<
            std::sync::Mutex<std::collections::HashMap<Glyph, std::sync::Arc<gpui::RenderImage>>>,
        > = std::sync::OnceLock::new();
        let cache = CACHE.get_or_init(Default::default);
        if let Some(img) = cache.lock().unwrap().get(&self) {
            return img.clone();
        }
        let bytes: &[u8] = match self {
            Glyph::A => include_bytes!("../../assets/buttons/a.png"),
            Glyph::B => include_bytes!("../../assets/buttons/b.png"),
        };
        let decoded = image::load_from_memory(bytes)
            .expect("embedded glyph PNG decodes")
            .to_rgba8();
        let (w, h) = decoded.dimensions();
        let mut bgra = image::RgbaImage::new(w, h);
        for (dst, src) in bgra.pixels_mut().zip(decoded.pixels()) {
            let [r, g, b, a] = src.0;
            // RenderImage wants BGRA.
            *dst = image::Rgba([b, g, r, a]);
        }
        let img = std::sync::Arc::new(gpui::RenderImage::new(vec![image::Frame::new(bgra)]));
        cache.lock().unwrap().insert(self, img.clone());
        img
    }

    fn element(self, size: f32) -> gpui::AnyElement {
        gpui::img(self.image())
            .size(px(size))
            .flex_shrink_0()
            .into_any_element()
    }
}

/// Responsive scale, same formula as the main app: full size at
/// >=1600x900 logical, ~0.8 at 1280x720 (150% scaling on the Ally).
#[derive(Clone, Copy)]
struct Layout {
    width: f32,
    scale: f32,
}

impl Layout {
    fn from_window(window: &Window) -> Self {
        let size = window.bounds().size;
        let width = size.width.as_f32().max(320.);
        let height = size.height.as_f32().max(240.);
        let scale = (width / 1600.).min(height / 900.).clamp(0.6, 1.0);
        Layout { width, scale }
    }

    fn s(&self, value: f32) -> gpui::Pixels {
        px(value * self.scale)
    }

    /// Content column width: capped for readability, never wider than
    /// the window minus margins.
    fn content_width(&self) -> gpui::Pixels {
        px(880f32.min(self.width - 48.))
    }
}

const DISCLAIMER: &[&str] = &[
    "ally-ally is a free, open-source control app for the ASUS ROG Ally and ROG Ally X, \
     distributed under the MIT License. It is provided \"as is\", without warranty of any \
     kind, express or implied, including but not limited to the warranties of \
     merchantability, fitness for a particular purpose, and non-infringement. In no event \
     shall the authors or copyright holders be liable for any claim, damages, or other \
     liability arising from, out of, or in connection with the software or its use.",
    "ally-ally is an independent project. It is not affiliated with, endorsed by, or \
     sponsored by ASUS, Microsoft, or Xbox. ASUS, ROG, and Armoury Crate are trademarks \
     of ASUSTeK Computer Inc.; Xbox and Game Bar are trademarks of Microsoft.",
    "What ally-ally changes on your device — please read this part:",
    "• It writes controller settings (button bindings, deadzones, vibration, RGB) to the \
     controller's firmware, and power/fan/battery settings to the system firmware \
     interface. These are the same settings Armoury Crate writes, but incorrect values \
     can affect thermals, battery charging, and controller behaviour. Custom TDP limits \
     above the Ally's stock 25–30 W sustained range are outside what its cooling and \
     power delivery were designed for.",
    "• To own the OEM buttons (Command Center, Armoury Crate, back paddles), ally-ally \
     can stop ASUS services. That is optional and reversible from the System page, but \
     Armoury Crate features will not work while those services are stopped. The ASUS \
     System Control Interface driver must stay installed.",
    "• The optional Xbox Game Bar widget is sideloaded: installing it trusts a \
     self-signed certificate (CN=ally-ally) in Local Machine > Trusted People, which \
     is why Windows will ask for administrator approval. You can remove the widget and \
     certificate later; the uninstaller notes what it leaves behind.",
    "By continuing you accept these terms and understand that you install and use \
     ally-ally at your own risk. If you do not agree, press B to exit — nothing has \
     been installed yet.",
];

pub struct InstallerApp {
    state: InstallerState,
    source: Source,
    focus: FocusHandle,
    disclaimer_scroll: ScrollHandle,
    _tasks: Vec<Task<()>>,
}

impl InstallerApp {
    fn new(
        uninstall: bool,
        offline_dir: Option<PathBuf>,
        nav_rx: flume::Receiver<NavEvent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut app = InstallerApp {
            state: if uninstall {
                InstallerState::uninstall()
            } else {
                InstallerState::default()
            },
            source: Source::from_env_and_args(offline_dir),
            focus,
            disclaimer_scroll: ScrollHandle::new(),
            _tasks: Vec::new(),
        };
        app._tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Ok(NavEvent::Press(button)) = nav_rx.recv_async().await {
                if this
                    .update_in(cx, |this, window, cx| {
                        this.handle_nav(button, window, cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        app
    }

    fn handle_nav(&mut self, button: NavButton, window: &mut Window, cx: &mut Context<Self>) {
        let action = self.state.handle_nav(button);
        if self.state.page == Page::Disclaimer {
            self.apply_disclaimer_scroll();
        }
        self.perform(action, window, cx);
    }

    fn apply_disclaimer_scroll(&self) {
        let max = self.disclaimer_scroll.max_offset().y.as_f32();
        let y = (self.state.disclaimer_scroll as f32 * 24.).clamp(0., max.max(0.));
        self.disclaimer_scroll.set_offset(point(px(0.), px(-y)));
    }

    fn perform(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            Action::None => {}
            Action::Exit => cx.quit(),
            Action::LaunchApp => {
                if let Err(e) = install::launch_app() {
                    crate::log!("launch failed: {e:#}");
                }
                cx.quit();
            }
            Action::StartInstall => {
                let (tx, rx) = flume::unbounded::<ProgressEvent>();
                install::spawn_install(
                    InstallOptions {
                        install_widget: self.state.install_widget,
                        claim_oem_widget: self.state.claim_oem_widget,
                        start_with_windows: self.state.start_with_windows,
                        source: self.source.clone(),
                    },
                    tx,
                );
                self.watch_progress(rx, window, cx);
            }
            Action::StartUninstall => {
                let (tx, rx) = flume::unbounded::<ProgressEvent>();
                install::spawn_uninstall(tx);
                self.watch_progress(rx, window, cx);
            }
        }
    }

    fn watch_progress(
        &mut self,
        rx: flume::Receiver<ProgressEvent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = rx.recv_async().await {
                if this
                    .update_in(cx, |this, _window, cx| {
                        match event {
                            ProgressEvent::StepStarted(step) => {
                                this.state.step_started(&step);
                            }
                            ProgressEvent::Progress(f) => {
                                this.state.progress = f.clamp(0., 1.);
                            }
                            ProgressEvent::Finished { widget } => {
                                this.state.install_finished(widget);
                            }
                            ProgressEvent::Failed(error) => {
                                this.state.install_failed(error);
                            }
                            ProgressEvent::UninstallFinished => {
                                this.state.page = Page::UninstallDone;
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn handle_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let button = match event.keystroke.key.as_str() {
            "up" => Some(NavButton::Up),
            "down" => Some(NavButton::Down),
            "left" => Some(NavButton::Left),
            "right" => Some(NavButton::Right),
            "enter" | "space" => Some(NavButton::Confirm),
            "escape" => Some(NavButton::Back),
            "pageup" => Some(NavButton::PrevPage),
            "pagedown" => Some(NavButton::NextPage),
            _ => None,
        };
        if let Some(button) = button {
            self.handle_nav(button, window, cx);
            cx.notify();
        }
    }

    // -- rendering ---------------------------------------------------------

    fn header(
        &self,
        layout: Layout,
        palette: Palette,
        title: &str,
        subtitle: String,
    ) -> gpui::AnyElement {
        div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(layout.s(6.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(layout.s(14.))
                    .child(
                        div()
                            .w(px(5.))
                            .h(layout.s(40.))
                            .rounded_full()
                            .bg(palette.accent),
                    )
                    .child(
                        div()
                            .min_w(px(0.))
                            .whitespace_normal()
                            .text_size(layout.s(34.))
                            .font_weight(FontWeight::BOLD)
                            .child(title.to_string()),
                    ),
            )
            .child(
                div()
                    .min_w(px(0.))
                    .whitespace_normal()
                    .text_size(layout.s(17.))
                    .text_color(palette.muted)
                    .child(subtitle),
            )
            .into_any_element()
    }

    /// Bottom button bar present on every page: WinUI Buttons with A/B
    /// controller glyphs, so mouse and controller users get the same
    /// actions. Clicks drive `handle_nav(Confirm/Back)` — the exact
    /// transitions the controller buttons take — except on Options, where
    /// the primary button is Install: clicking it focuses the Install row
    /// first (controller A still toggles the focused row, as before).
    /// `primary`/`secondary` are (label, focus Install row first).
    fn button_bar(
        &self,
        layout: Layout,
        palette: Palette,
        hint: Option<&str>,
        primary: Option<(&str, bool)>,
        secondary: Option<&str>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let glyph_size = layout.s(24.).as_f32();
        let button_content = |glyph: Glyph, label: &str| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(layout.s(10.))
                .child(glyph.element(glyph_size))
                .child(label.to_string())
                .into_any_element()
        };
        let mut bar = div()
            .flex_shrink_0()
            .pt(layout.s(18.))
            .flex()
            .flex_row()
            .items_center()
            .gap(layout.s(12.));
        if let Some(hint) = hint {
            bar = bar.child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .whitespace_normal()
                    .text_size(layout.s(15.))
                    .text_color(palette.faint)
                    .child(hint.to_string()),
            );
        } else {
            bar = bar.child(div().flex_1().min_w(px(0.)));
        }
        if let Some(label) = secondary {
            let entity = cx.entity();
            bar = bar.child(
                Button::new("bar-back")
                    .content(button_content(Glyph::B, label))
                    .on_click(move |_event, window, app| {
                        let _ = entity.update(app, |this, cx| {
                            this.handle_nav(NavButton::Back, window, cx);
                            cx.notify();
                        });
                    }),
            );
        }
        if let Some((label, focus_install)) = primary {
            let entity = cx.entity();
            bar = bar.child(
                Button::new("bar-confirm")
                    .accent()
                    .content(button_content(Glyph::A, label))
                    .on_click(move |_event, window, app| {
                        let _ = entity.update(app, |this, cx| {
                            if focus_install {
                                this.state.option_focus = OptionRow::Install as usize;
                            }
                            this.handle_nav(NavButton::Confirm, window, cx);
                            cx.notify();
                        });
                    }),
            );
        }
        bar.into_any_element()
    }

    fn card(&self, layout: Layout, palette: Palette) -> gpui::Div {
        div()
            .flex_1()
            .min_h(px(0.))
            .mt(layout.s(24.))
            .p(layout.s(24.))
            .rounded_2xl()
            .border_1()
            .border_color(palette.border)
            .bg(palette.panel)
            .flex()
            .flex_col()
    }

    fn render_disclaimer(
        &self,
        layout: Layout,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let paragraphs: Vec<_> = DISCLAIMER
            .iter()
            .map(|text| {
                div()
                    .flex_shrink_0()
                    .min_w(px(0.))
                    .whitespace_normal()
                    .text_size(layout.s(17.))
                    .text_color(palette.text)
                    .child(text.to_string())
                    .into_any_element()
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .child(self.header(
                layout,
                palette,
                "Install ally-ally",
                format!(
                    "Version {} · a controller-first control app for ROG Ally / Ally X. \
                     Please read the terms below.",
                    release::VERSION
                ),
            ))
            .child(
                self.card(layout, palette).child(
                    div()
                        .id("disclaimer")
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_y_scroll()
                        .track_scroll(&self.disclaimer_scroll)
                        .flex()
                        .flex_col()
                        .gap(layout.s(16.))
                        .children(paragraphs),
                ),
            )
            .child(self.button_bar(
                layout,
                palette,
                Some("↑ ↓ / LB RB scroll"),
                Some(("Accept and continue", false)),
                Some("Exit"),
                cx,
            ))
            .into_any_element()
    }

    fn option_row(
        &self,
        layout: Layout,
        palette: Palette,
        row: OptionRow,
        label: &str,
        hint: &str,
        checked: Option<bool>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let focused = self.state.focused_option() == row;
        let checkbox: gpui::AnyElement = match checked {
            Some(is_checked) => {
                let entity = cx.entity();
                CheckBox::new(gpui::ElementId::named_usize("option-check", row as usize))
                    .checked(is_checked)
                    .on_change(move |_state, window, app| {
                        let _ = entity.update(app, |this, cx| {
                            this.state.option_focus = row as usize;
                            this.handle_nav(NavButton::Confirm, window, cx);
                            cx.notify();
                        });
                    })
                    .into_any_element()
            }
            None => div().flex_shrink_0().size(layout.s(30.)).into_any_element(),
        };
        div()
            .id(gpui::ElementId::named_usize("option", row as usize))
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(layout.s(16.))
            .px(layout.s(20.))
            .py(layout.s(18.))
            .rounded_xl()
            .border_1()
            .border_color(if focused {
                palette.accent
            } else {
                palette.border
            })
            .bg(if focused {
                palette.card_selected
            } else {
                palette.card
            })
            .cursor_pointer()
            .hover(|this| this.bg(palette.card_selected))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.state.option_focus = row as usize;
                this.handle_nav(NavButton::Confirm, window, cx);
                cx.notify();
            }))
            .child(checkbox)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .min_w(px(0.))
                            .whitespace_normal()
                            .text_size(layout.s(20.))
                            .when(focused, |this| this.font_weight(FontWeight::SEMIBOLD))
                            .child(label.to_string()),
                    )
                    .child(
                        div()
                            .min_w(px(0.))
                            .whitespace_normal()
                            .text_size(layout.s(15.))
                            .text_color(palette.muted)
                            .child(hint.to_string()),
                    ),
            )
            .into_any_element()
    }

    fn render_options(
        &self,
        layout: Layout,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let install_dir = release::install_dir();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .child(self.header(
                layout,
                palette,
                "Install options",
                format!(
                    "ally-ally {} will be installed to {}. No administrator rights are \
                     needed for the app itself.",
                    release::VERSION,
                    install_dir.display()
                ),
            ))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .mt(layout.s(24.))
                    .flex()
                    .flex_col()
                    .gap(layout.s(12.))
                    .child(self.option_row(
                        layout,
                        palette,
                        OptionRow::Widget,
                        "Install Xbox Game Bar widget",
                        "Quick settings (TDP, refresh rate, controller mode) inside Game Bar. \
                         Windows will ask for administrator approval to trust the widget's \
                         signing certificate.",
                        Some(self.state.install_widget),
                        cx,
                    ))
                    .child(self.option_row(
                        layout,
                        palette,
                        OptionRow::ClaimOemWidget,
                        "Make ally-ally the OEM Game Bar widget",
                        "Claims the OEM widget slot so the Command Center button opens                          ally-ally quick settings instead of ASUS's widget. ASUS's                          setting is backed up and restored on uninstall.",
                        Some(self.state.claim_oem_widget),
                        cx,
                    ))
                    .child(self.option_row(
                        layout,
                        palette,
                        OptionRow::Autostart,
                        "Start ally-ally with Windows",
                        "Starts the background daemon (ally-ally-daemon.exe) at sign-in so \
                         OEM-button bindings and the Game Bar widget work without opening \
                         the app first. No window opens.",
                        Some(self.state.start_with_windows),
                        cx,
                    ))
                    .child(self.option_row(
                        layout,
                        palette,
                        OptionRow::Install,
                        "Install",
                        "Downloads ally-ally, verifies its checksum, and installs it.",
                        None,
                        cx,
                    )),
            )
            .child(self.button_bar(
                layout,
                palette,
                Some("↑ ↓ move · A toggle / select"),
                Some(("Install", true)),
                Some("Back"),
                cx,
            ))
            .into_any_element()
    }

    fn render_progress(
        &self,
        layout: Layout,
        palette: Palette,
        uninstall: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let percent = (self.state.progress * 100.).round() as i32;
        let mut steps: Vec<gpui::AnyElement> = self
            .state
            .completed_steps
            .iter()
            .map(|step| {
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_row()
                    .gap(layout.s(10.))
                    .text_size(layout.s(16.))
                    .text_color(palette.muted)
                    .child(div().text_color(palette.good).child("✓"))
                    .child(div().min_w(px(0.)).whitespace_normal().child(step.clone()))
                    .into_any_element()
            })
            .collect();
        if !self.state.current_step.is_empty() {
            steps.push(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_row()
                    .gap(layout.s(10.))
                    .text_size(layout.s(16.))
                    .child(div().text_color(palette.accent).child("›"))
                    .child(
                        div()
                            .min_w(px(0.))
                            .whitespace_normal()
                            .child(self.state.current_step.clone()),
                    )
                    .into_any_element(),
            );
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .child(self.header(
                layout,
                palette,
                if uninstall {
                    "Uninstalling…"
                } else {
                    "Installing…"
                },
                if uninstall {
                    "Removing ally-ally.".into()
                } else {
                    format!("Installing ally-ally {}.", release::VERSION)
                },
            ))
            .child(
                self.card(layout, palette)
                    .child(
                        ProgressBar::new("install-progress")
                            .value((self.state.progress.clamp(0., 1.) * 100.) as f64)
                            .range(0., 100.)
                            .indeterminate(uninstall),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .pt(layout.s(10.))
                            .text_size(layout.s(15.))
                            .text_color(palette.muted)
                            .child(format!("{percent}%")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.))
                            .mt(layout.s(18.))
                            .flex()
                            .flex_col()
                            .gap(layout.s(8.))
                            .children(steps),
                    ),
            )
            .child(self.button_bar(layout, palette, Some("Please wait…"), None, None, cx))
            .into_any_element()
    }

    fn render_failed(
        &self,
        layout: Layout,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .child(
                self.header(
                    layout,
                    palette,
                    "Install failed",
                    "Nothing was left half-installed that a retry can't fix. Details are in \
                 %LOCALAPPDATA%\\ally-ally\\logs."
                        .into(),
                ),
            )
            .child(
                div().flex_1().min_h(px(0.)).mt(layout.s(24.)).child(
                    InfoBar::new("install-failed")
                        .severity(InfoBarSeverity::Error)
                        .title("Install failed")
                        .message(
                            self.state
                                .error
                                .clone()
                                .unwrap_or_else(|| "Unknown error.".into()),
                        )
                        .closable(false),
                ),
            )
            .child(self.button_bar(
                layout,
                palette,
                None,
                Some(("Retry", false)),
                Some("Back"),
                cx,
            ))
            .into_any_element()
    }

    fn render_done(
        &self,
        layout: Layout,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let widget_note = self.state.widget_outcome.done_message();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .child(self.header(
                layout,
                palette,
                "ally-ally is installed",
                format!(
                    "Version {} is in {}.",
                    release::VERSION,
                    release::install_dir().display()
                ),
            ))
            .child(
                self.card(layout, palette)
                    .child(
                        div()
                            .min_w(px(0.))
                            .whitespace_normal()
                            .text_size(layout.s(18.))
                            .child(
                                "Press A to open ally-ally. The app starts its background \
                                 daemon, which keeps your OEM-button bindings and the Game \
                                 Bar widget working. B (or closing the window) exits the \
                                 app only — the daemon keeps running; to stop both, use \
                                 Quit on the System page.",
                            ),
                    )
                    .when_some(widget_note, |this, note| {
                        this.child(
                            div().mt(layout.s(18.)).child(
                                InfoBar::new("widget-note")
                                    .severity(InfoBarSeverity::Warning)
                                    .message(note)
                                    .closable(false),
                            ),
                        )
                    }),
            )
            .child(self.button_bar(
                layout,
                palette,
                None,
                Some(("Open ally-ally", false)),
                Some("Close"),
                cx,
            ))
            .into_any_element()
    }

    fn render_uninstall_confirm(
        &self,
        layout: Layout,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .child(self.header(
                layout,
                palette,
                "Uninstall ally-ally?",
                format!(
                    "This removes the app and its background daemon from {}, its Start \
                     Menu shortcut, startup entry, and the Game Bar widget package. \
                     Both are stopped first if running.",
                    release::install_dir().display()
                ),
            ))
            .child(
                self.card(layout, palette).child(
                    div()
                        .min_w(px(0.))
                        .whitespace_normal()
                        .text_size(layout.s(17.))
                        .child(
                            "Left behind on purpose: your settings in \
                             %APPDATA%\\ally-ally and logs in %LOCALAPPDATA%\\ally-ally\\logs \
                             (delete them manually for a clean slate), and the widget's \
                             signing certificate in Local Machine > Trusted People \
                             (removing it needs administrator rights). Controller bindings \
                             already written to firmware stay as they are.",
                        ),
                ),
            )
            .child(self.button_bar(
                layout,
                palette,
                None,
                Some(("Uninstall", false)),
                Some("Cancel"),
                cx,
            ))
            .into_any_element()
    }

    fn render_uninstall_done(
        &self,
        layout: Layout,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .child(
                self.header(
                    layout,
                    palette,
                    "ally-ally uninstalled",
                    "The app, its background daemon, shortcut, startup entry, and Game Bar \
                 widget package are removed."
                        .into(),
                ),
            )
            .child(
                self.card(layout, palette).child(
                    div()
                        .min_w(px(0.))
                        .whitespace_normal()
                        .text_size(layout.s(17.))
                        .child(
                            "Settings (%APPDATA%\\ally-ally), logs, and the widget signing \
                             certificate (Local Machine > Trusted People) were left in \
                             place; remove them manually if you want them gone.",
                        ),
                ),
            )
            .child(self.button_bar(layout, palette, None, Some(("Close", false)), None, cx))
            .into_any_element()
    }
}

impl Render for InstallerApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let layout = Layout::from_window(window);
        let palette = Palette::resolve(cx);
        let page = match self.state.page {
            Page::Disclaimer => self.render_disclaimer(layout, palette, cx),
            Page::Options => self.render_options(layout, palette, cx),
            Page::Progress => self.render_progress(layout, palette, false, cx),
            Page::Failed => self.render_failed(layout, palette, cx),
            Page::Done => self.render_done(layout, palette, cx),
            Page::UninstallConfirm => self.render_uninstall_confirm(layout, palette, cx),
            Page::UninstallProgress => self.render_progress(layout, palette, true, cx),
            Page::UninstallDone => self.render_uninstall_done(layout, palette, cx),
        };
        div()
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_row()
            .justify_center()
            // No background: the WinUiRoot Mica backdrop shows through.
            .text_color(palette.text)
            .font_family("Segoe UI Variable Text")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_key(event, window, cx);
            }))
            .child(
                div()
                    .w(layout.content_width())
                    .h_full()
                    .min_h(px(0.))
                    .py(layout.s(40.))
                    .flex()
                    .flex_col()
                    .child(page),
            )
    }
}

pub fn run(uninstall: bool, offline_dir: Option<PathBuf>) {
    let (nav_tx, nav_rx) = flume::unbounded::<NavEvent>();
    crate::input::spawn_poller(nav_tx);

    gpui_platform::application().run(move |cx| {
        gpui_winui::init(cx);
        cx.set_quit_mode(QuitMode::Explicit);
        let bounds = cx
            .primary_display()
            .map(|display| display.bounds())
            .unwrap_or_else(|| Bounds::centered(None, size(px(1920.), px(1080.)), cx));
        WinUiRoot::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Fullscreen(bounds)),
                titlebar: None,
                focus: true,
                show: true,
                ..Default::default()
            },
            SystemBackdrop::Mica,
            cx,
            move |window, cx| {
                cx.new(|cx| InstallerApp::new(uninstall, offline_dir, nav_rx, window, cx))
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}

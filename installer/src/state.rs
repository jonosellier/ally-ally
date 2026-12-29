//! Pure installer state machine: pages, options, and navigation
//! transitions. Kept free of GPUI/IO so it is unit-testable; the UI
//! renders it and the install engine reports progress into it.

use crate::input::NavButton;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// Welcome + legal disclaimer (scrollable).
    Disclaimer,
    /// Install options + Install button.
    Options,
    /// Install running; progress + steps.
    Progress,
    /// Install failed; retry / back.
    Failed,
    /// Installed; launch or close.
    Done,
    /// --uninstall confirmation.
    UninstallConfirm,
    /// --uninstall running.
    UninstallProgress,
    /// --uninstall finished.
    UninstallDone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidgetOutcome {
    NotRequested,
    Installed,
    /// UAC declined.
    Skipped,
    Failed,
}

impl WidgetOutcome {
    pub fn done_message(&self) -> Option<&'static str> {
        match self {
            WidgetOutcome::NotRequested | WidgetOutcome::Installed => None,
            WidgetOutcome::Skipped => Some(
                "The Game Bar widget was skipped (administrator approval was declined). \
                 You can install it later by running this installer again.",
            ),
            WidgetOutcome::Failed => Some(
                "The Game Bar widget could not be installed (see the installer log). \
                 The main app is installed and ready; you can retry the widget by \
                 running this installer again.",
            ),
        }
    }
}

/// Rows on the Options page, in focus order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionRow {
    Widget,
    ClaimOemWidget,
    Autostart,
    Install,
}

impl OptionRow {
    pub const ALL: [OptionRow; 4] = [
        OptionRow::Widget,
        OptionRow::ClaimOemWidget,
        OptionRow::Autostart,
        OptionRow::Install,
    ];
}

/// What the UI should do after a navigation event. Side effects (exit,
/// start install, launch app) are returned, not performed here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Exit,
    StartInstall,
    LaunchApp,
    StartUninstall,
}

#[derive(Debug, Clone)]
pub struct InstallerState {
    pub page: Page,
    pub install_widget: bool,
    /// Claim the OEM Game Bar widget slot (displaces ASUS's widget).
    pub claim_oem_widget: bool,
    pub start_with_windows: bool,
    /// Focused row index on the Options page.
    pub option_focus: usize,
    /// Disclaimer scroll offset in lines (UI clamps to content).
    pub disclaimer_scroll: i32,
    /// 0.0..=1.0 overall install progress.
    pub progress: f32,
    pub current_step: String,
    pub completed_steps: Vec<String>,
    pub error: Option<String>,
    pub widget_outcome: WidgetOutcome,
}

impl Default for InstallerState {
    fn default() -> Self {
        InstallerState {
            page: Page::Disclaimer,
            install_widget: true,
            claim_oem_widget: false,
            start_with_windows: false,
            option_focus: 0,
            disclaimer_scroll: 0,
            progress: 0.0,
            current_step: String::new(),
            completed_steps: Vec::new(),
            error: None,
            widget_outcome: WidgetOutcome::NotRequested,
        }
    }
}

impl InstallerState {
    pub fn uninstall() -> Self {
        InstallerState {
            page: Page::UninstallConfirm,
            ..Default::default()
        }
    }

    pub fn focused_option(&self) -> OptionRow {
        OptionRow::ALL[self.option_focus.min(OptionRow::ALL.len() - 1)]
    }

    /// Handle one navigation press. Returns the side effect for the UI.
    pub fn handle_nav(&mut self, button: NavButton) -> Action {
        match self.page {
            Page::Disclaimer => match button {
                NavButton::Up | NavButton::PrevPage => {
                    self.disclaimer_scroll = (self.disclaimer_scroll - 3).max(0);
                    Action::None
                }
                NavButton::Down | NavButton::NextPage => {
                    self.disclaimer_scroll += 3;
                    Action::None
                }
                NavButton::Confirm => {
                    self.page = Page::Options;
                    Action::None
                }
                NavButton::Back => Action::Exit,
                _ => Action::None,
            },
            Page::Options => match button {
                NavButton::Up => {
                    self.option_focus = self.option_focus.saturating_sub(1);
                    Action::None
                }
                NavButton::Down => {
                    self.option_focus = (self.option_focus + 1).min(OptionRow::ALL.len() - 1);
                    Action::None
                }
                NavButton::Confirm | NavButton::Left | NavButton::Right => {
                    match self.focused_option() {
                        OptionRow::Widget => {
                            self.install_widget = !self.install_widget;
                            if !self.install_widget {
                                self.claim_oem_widget = false;
                            }
                            Action::None
                        }
                        OptionRow::ClaimOemWidget => {
                            self.claim_oem_widget = !self.claim_oem_widget;
                            if self.claim_oem_widget {
                                self.install_widget = true;
                            }
                            Action::None
                        }
                        OptionRow::Autostart => {
                            self.start_with_windows = !self.start_with_windows;
                            Action::None
                        }
                        OptionRow::Install => {
                            if button == NavButton::Confirm {
                                self.begin_progress();
                                Action::StartInstall
                            } else {
                                Action::None
                            }
                        }
                    }
                }
                NavButton::Back => {
                    self.page = Page::Disclaimer;
                    Action::None
                }
                _ => Action::None,
            },
            Page::Progress | Page::UninstallProgress => Action::None,
            Page::Failed => match button {
                NavButton::Confirm => {
                    self.begin_progress();
                    Action::StartInstall
                }
                NavButton::Back => {
                    self.page = Page::Options;
                    self.error = None;
                    Action::None
                }
                _ => Action::None,
            },
            Page::Done => match button {
                NavButton::Confirm => Action::LaunchApp,
                NavButton::Back => Action::Exit,
                _ => Action::None,
            },
            Page::UninstallConfirm => match button {
                NavButton::Confirm => {
                    self.page = Page::UninstallProgress;
                    self.current_step = "Removing ally-ally…".into();
                    Action::StartUninstall
                }
                NavButton::Back => Action::Exit,
                _ => Action::None,
            },
            Page::UninstallDone => match button {
                NavButton::Confirm | NavButton::Back => Action::Exit,
                _ => Action::None,
            },
        }
    }

    fn begin_progress(&mut self) {
        self.page = Page::Progress;
        self.progress = 0.0;
        self.current_step = "Preparing…".into();
        self.completed_steps.clear();
        self.error = None;
        self.widget_outcome = if self.install_widget {
            WidgetOutcome::Failed // until the widget step reports otherwise
        } else {
            WidgetOutcome::NotRequested
        };
    }

    pub fn step_started(&mut self, step: &str) {
        if !self.current_step.is_empty() && self.current_step != "Preparing…" {
            self.completed_steps.push(self.current_step.clone());
        }
        self.current_step = step.to_string();
    }

    pub fn install_finished(&mut self, widget: WidgetOutcome) {
        if !self.current_step.is_empty() {
            self.completed_steps.push(self.current_step.clone());
            self.current_step.clear();
        }
        self.progress = 1.0;
        self.widget_outcome = widget;
        self.page = Page::Done;
    }

    pub fn install_failed(&mut self, error: String) {
        self.error = Some(error);
        self.page = Page::Failed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disclaimer_scroll_accept_exit() {
        let mut s = InstallerState::default();
        assert_eq!(s.page, Page::Disclaimer);
        assert_eq!(s.handle_nav(NavButton::Down), Action::None);
        assert_eq!(s.disclaimer_scroll, 3);
        s.handle_nav(NavButton::Up);
        s.handle_nav(NavButton::Up);
        assert_eq!(s.disclaimer_scroll, 0);
        assert_eq!(s.handle_nav(NavButton::Back), Action::Exit);
        assert_eq!(s.handle_nav(NavButton::Confirm), Action::None);
        assert_eq!(s.page, Page::Options);
    }

    #[test]
    fn options_toggle_and_install() {
        let mut s = InstallerState::default();
        s.handle_nav(NavButton::Confirm); // -> Options
        assert!(s.install_widget);
        assert!(!s.start_with_windows);
        s.handle_nav(NavButton::Confirm); // toggle widget off
        assert!(!s.install_widget);
        s.handle_nav(NavButton::Down);
        s.handle_nav(NavButton::Confirm); // claim OEM widget on (forces widget on)
        assert!(s.claim_oem_widget);
        assert!(s.install_widget);
        s.handle_nav(NavButton::Down);
        s.handle_nav(NavButton::Confirm); // autostart on
        assert!(s.start_with_windows);
        s.handle_nav(NavButton::Down);
        s.handle_nav(NavButton::Down); // clamped at Install
        assert_eq!(s.focused_option(), OptionRow::Install);
        assert_eq!(s.handle_nav(NavButton::Left), Action::None);
        assert_eq!(s.handle_nav(NavButton::Confirm), Action::StartInstall);
        assert_eq!(s.page, Page::Progress);
        // Nav is inert while installing.
        assert_eq!(s.handle_nav(NavButton::Back), Action::None);
        assert_eq!(s.page, Page::Progress);
    }

    #[test]
    fn options_back_returns_to_disclaimer() {
        let mut s = InstallerState::default();
        s.handle_nav(NavButton::Confirm);
        s.handle_nav(NavButton::Back);
        assert_eq!(s.page, Page::Disclaimer);
    }

    #[test]
    fn failed_retry_and_back() {
        let mut s = InstallerState::default();
        s.handle_nav(NavButton::Confirm);
        s.option_focus = 3; // Install row
        s.handle_nav(NavButton::Confirm);
        s.install_failed("network down".into());
        assert_eq!(s.page, Page::Failed);
        assert_eq!(s.handle_nav(NavButton::Confirm), Action::StartInstall);
        assert_eq!(s.page, Page::Progress);
        s.install_failed("still down".into());
        s.handle_nav(NavButton::Back);
        assert_eq!(s.page, Page::Options);
        assert!(s.error.is_none());
    }

    #[test]
    fn done_launch_or_exit_and_widget_message() {
        let mut s = InstallerState::default();
        s.install_finished(WidgetOutcome::Skipped);
        assert_eq!(s.page, Page::Done);
        assert!(s.widget_outcome.done_message().is_some());
        assert_eq!(s.handle_nav(NavButton::Confirm), Action::LaunchApp);
        assert_eq!(s.handle_nav(NavButton::Back), Action::Exit);
        assert!(WidgetOutcome::Installed.done_message().is_none());
        assert!(WidgetOutcome::NotRequested.done_message().is_none());
    }

    #[test]
    fn uninstall_flow() {
        let mut s = InstallerState::uninstall();
        assert_eq!(s.page, Page::UninstallConfirm);
        assert_eq!(s.handle_nav(NavButton::Back), Action::Exit);
        assert_eq!(s.handle_nav(NavButton::Confirm), Action::StartUninstall);
        assert_eq!(s.page, Page::UninstallProgress);
    }
}

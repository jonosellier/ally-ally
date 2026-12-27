using Microsoft.Gaming.XboxGameBar;
using System;
using System.Collections.Generic;
using System.Threading.Tasks;
using Windows.UI.Xaml;
using Windows.UI.Xaml.Controls;
using Windows.UI.Xaml.Navigation;

namespace AllyAllyWidget
{
    /// <summary>
    /// Quick-settings page. All state lives in the ally-ally daemon; this
    /// page is a thin view over the named-pipe IPC (see DaemonClient).
    /// Controller navigation is XAML's built-in XY focus (D-pad + A);
    /// LB/RB are reserved by Game Bar for switching widgets.
    /// </summary>
    public sealed partial class MainPage : Page
    {
        private XboxGameBarWidget widget;
        private readonly DispatcherTimer refreshTimer;
        private readonly DispatcherTimer tdpDebounceTimer;

        // True while we are pushing daemon state into the controls, so the
        // resulting Checked/ValueChanged events don't echo back as requests.
        private bool applyingState;
        private bool daemonAvailable;
        private bool initialFocusSet;

        // Requests are serialised: each is a fresh pipe connection, and
        // rapid control changes must not be dropped or reordered.
        private sealed class PendingRequest
        {
            public Func<Task<DaemonState>> Request;
            public bool ShowError;
            public bool IsRefresh;
        }

        private readonly Queue<PendingRequest> pendingRequests =
            new Queue<PendingRequest>();
        private bool processingRequests;

        public MainPage()
        {
            InitializeComponent();

            refreshTimer = new DispatcherTimer();
            refreshTimer.Interval = TimeSpan.FromSeconds(5);
            refreshTimer.Tick += RefreshTimer_Tick;

            tdpDebounceTimer = new DispatcherTimer();
            tdpDebounceTimer.Interval = TimeSpan.FromMilliseconds(300);
            tdpDebounceTimer.Tick += TdpDebounceTimer_Tick;

            Loaded += MainPage_Loaded;
            Unloaded += MainPage_Unloaded;
        }

        protected override void OnNavigatedTo(NavigationEventArgs e)
        {
            base.OnNavigatedTo(e);
            widget = e.Parameter as XboxGameBarWidget;
            if (widget != null)
            {
                RequestedTheme = widget.RequestedTheme;
                widget.RequestedThemeChanged += Widget_RequestedThemeChanged;
                widget.VisibleChanged += Widget_VisibleChanged;
            }
        }

        private async void MainPage_Loaded(object sender, RoutedEventArgs e)
        {
            WidgetLog.Write("MainPage loaded; refreshing");
            await RefreshAsync();
            WidgetLog.Write("initial refresh done");
            refreshTimer.Start();

            if (!initialFocusSet)
            {
                initialFocusSet = true;
                // Deliberate initial focus for controller navigation.
                PerfPerformance.Focus(FocusState.Programmatic);
            }
        }

        private void MainPage_Unloaded(object sender, RoutedEventArgs e)
        {
            refreshTimer.Stop();
            tdpDebounceTimer.Stop();
            if (widget != null)
            {
                widget.RequestedThemeChanged -= Widget_RequestedThemeChanged;
                widget.VisibleChanged -= Widget_VisibleChanged;
            }
        }

        private void Widget_RequestedThemeChanged(XboxGameBarWidget sender, object args)
        {
            // Game Bar raises these on its own thread; touching the
            // widget object or UI from there throws 0x8001010E.
            var theme = sender.RequestedTheme;
            _ = Dispatcher.RunAsync(Windows.UI.Core.CoreDispatcherPriority.Normal,
                () => { RequestedTheme = theme; });
        }

        private void Widget_VisibleChanged(XboxGameBarWidget sender, object args)
        {
            bool visible = sender.Visible;
            _ = Dispatcher.RunAsync(Windows.UI.Core.CoreDispatcherPriority.Normal,
                async () =>
                {
                    if (visible)
                    {
                        await RefreshAsync();
                        refreshTimer.Start();
                    }
                    else
                    {
                        refreshTimer.Stop();
                    }
                });
        }

        private async void RefreshTimer_Tick(object sender, object e)
        {
            if (widget == null || widget.Visible)
            {
                await RefreshAsync();
            }
        }

        // ---- IPC plumbing -------------------------------------------------

        private async Task RefreshAsync()
        {
            await RunRequestAsync(() => DaemonClient.GetStateAsync(),
                showError: false, isRefresh: true);
        }

        private async Task RunRequestAsync(Func<Task<DaemonState>> request,
            bool showError, bool isRefresh = false)
        {
            // Coalesce redundant refreshes; never drop a user action.
            if (isRefresh)
            {
                foreach (PendingRequest pending in pendingRequests)
                {
                    if (pending.IsRefresh) return;
                }
            }

            pendingRequests.Enqueue(new PendingRequest
            {
                Request = request,
                ShowError = showError,
                IsRefresh = isRefresh
            });

            if (processingRequests) return;
            processingRequests = true;
            try
            {
                while (pendingRequests.Count > 0)
                {
                    PendingRequest next = pendingRequests.Dequeue();
                    try
                    {
                        DaemonState state = await next.Request();
                        WidgetLog.Write("request ok: mode=" + state.Mode +
                            " spl=" + state.Spl + " refresh=" + state.RefreshHz);
                        ApplyState(state);
                        SetDaemonAvailable(true);
                        StatusText.Text = "";
                    }
                    catch (DaemonUnavailableException ex)
                    {
                        WidgetLog.Write("daemon unavailable: " + ex.InnerException);
                        SetDaemonAvailable(false);
                        // Queued actions would fail the same way; drop them
                        // rather than replaying stale intent on recovery.
                        pendingRequests.Clear();
                    }
                    catch (DaemonErrorException ex)
                    {
                        SetDaemonAvailable(true);
                        if (next.ShowError)
                        {
                            StatusText.Text = ex.Message;
                        }
                    }
                    catch (Exception ex)
                    {
                        WidgetLog.Write("request failed: " + ex);
                        if (next.ShowError)
                        {
                            StatusText.Text = ex.Message;
                        }
                    }
                }
            }
            finally
            {
                processingRequests = false;
            }
        }

        private void SetDaemonAvailable(bool available)
        {
            daemonAvailable = available;
            DaemonDownPanel.Visibility = available ? Visibility.Collapsed : Visibility.Visible;
            ControlsPanel.IsHitTestVisible = available;
            ControlsPanel.Opacity = available ? 1.0 : 0.45;
            OpenAppButton.IsEnabled = available;
        }

        private void ApplyState(DaemonState state)
        {
            applyingState = true;
            try
            {
                string battery = state.BatteryPercent.HasValue
                    ? state.BatteryPercent.Value + "%" + (state.OnAc ? " (AC)" : "")
                    : (state.OnAc ? "AC" : "Battery");
                string temp = state.CpuTempC.HasValue
                    ? " · CPU " + Math.Round(state.CpuTempC.Value) + "°C"
                    : "";
                string model = string.IsNullOrEmpty(state.Model) ? "ROG Ally" : state.Model;
                HeaderDetailText.Text = model + " · " + battery + temp;

                PerfSilent.IsChecked = state.Mode == "Silent";
                PerfPerformance.IsChecked = state.Mode == "Performance";
                PerfTurbo.IsChecked = state.Mode == "Turbo";

                double spl = Math.Max(TdpSlider.Minimum, Math.Min(TdpSlider.Maximum, state.Spl));
                TdpSlider.Value = spl;
                TdpValueText.Text = state.Spl + " W";
                CustomLimitsText.Visibility =
                    state.CustomLimits ? Visibility.Visible : Visibility.Collapsed;
                if (state.CustomLimits)
                {
                    CustomLimitsText.Text = "Custom power limits active (sPPT " +
                        state.Sppt + " W, fPPT " + state.Fppt + " W)";
                }

                Refresh60.IsChecked = state.RefreshHz <= 60;
                Refresh120.IsChecked = state.RefreshHz > 60;

                ControllerAuto.IsChecked = state.ControllerMode == "Auto";
                ControllerGamepad.IsChecked = state.ControllerMode == "Gamepad";
                ControllerDesktop.IsChecked = state.ControllerMode == "Mouse";
                // "Skip" (don't touch) has no quick-settings entry; leave all
                // three unchecked rather than misrepresenting the state.

                Battery80.IsChecked = state.BatteryLimit <= 80;
                Battery100.IsChecked = state.BatteryLimit > 80;
            }
            finally
            {
                applyingState = false;
            }
        }

        // ---- Control handlers --------------------------------------------

        private async void PerfMode_Checked(object sender, RoutedEventArgs e)
        {
            if (applyingState || !daemonAvailable) return;
            string mode = null;
            if (sender == PerfSilent) mode = "Silent";
            else if (sender == PerfPerformance) mode = "Performance";
            else if (sender == PerfTurbo) mode = "Turbo";
            if (mode == null) return;
            await RunRequestAsync(() => DaemonClient.SetPerfModeAsync(mode), showError: true);
        }

        private void TdpSlider_ValueChanged(object sender,
            Windows.UI.Xaml.Controls.Primitives.RangeBaseValueChangedEventArgs e)
        {
            TdpValueText.Text = ((int)Math.Round(e.NewValue)) + " W";
            if (applyingState || !daemonAvailable) return;
            // Debounce: dragging / holding D-pad left-right shouldn't spam
            // the daemon (each request is a fresh pipe connection).
            tdpDebounceTimer.Stop();
            tdpDebounceTimer.Start();
        }

        private async void TdpDebounceTimer_Tick(object sender, object e)
        {
            tdpDebounceTimer.Stop();
            int spl = (int)Math.Round(TdpSlider.Value);
            await RunRequestAsync(() => DaemonClient.SetTdpAsync(spl), showError: true);
        }

        private async void Refresh_Checked(object sender, RoutedEventArgs e)
        {
            if (applyingState || !daemonAvailable) return;
            int hz = sender == Refresh60 ? 60 : 120;
            await RunRequestAsync(() => DaemonClient.SetRefreshAsync(hz), showError: true);
        }

        private async void ControllerMode_Checked(object sender, RoutedEventArgs e)
        {
            if (applyingState || !daemonAvailable) return;
            string mode = null;
            if (sender == ControllerAuto) mode = "Auto";
            else if (sender == ControllerGamepad) mode = "Gamepad";
            else if (sender == ControllerDesktop) mode = "Mouse";
            if (mode == null) return;
            await RunRequestAsync(() => DaemonClient.SetControllerModeAsync(mode), showError: true);
        }

        private async void BatteryLimit_Checked(object sender, RoutedEventArgs e)
        {
            if (applyingState || !daemonAvailable) return;
            int percent = sender == Battery80 ? 80 : 100;
            await RunRequestAsync(() => DaemonClient.SetBatteryLimitAsync(percent), showError: true);
        }

        private async void OpenAppButton_Click(object sender, RoutedEventArgs e)
        {
            await RunRequestAsync(() => DaemonClient.OpenAppAsync(), showError: true);
        }

        private async void RetryButton_Click(object sender, RoutedEventArgs e)
        {
            await RefreshAsync();
            if (DaemonDownPanel.Visibility == Visibility.Collapsed)
            {
                PerfPerformance.Focus(FocusState.Programmatic);
            }
        }
    }
}

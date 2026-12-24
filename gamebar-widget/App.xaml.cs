using Microsoft.Gaming.XboxGameBar;
using System;
using Windows.ApplicationModel;
using Windows.ApplicationModel.Activation;
using Windows.UI.Xaml;
using Windows.UI.Xaml.Controls;
using Windows.UI.Xaml.Navigation;

namespace AllyAllyWidget
{
    /// <summary>
    /// Game Bar widget entry point. Game Bar activates the app through the
    /// ms-gamebarwidget protocol; on launch activation we must create and
    /// retain an <see cref="XboxGameBarWidget"/> for the lifetime of the app
    /// (it owns the IPC channel back to Game Bar), then navigate to the
    /// widget page, passing the widget object along.
    /// </summary>
    sealed partial class App : Application
    {
        // Must match the AppExtension Id in Package.appxmanifest.
        public const string WidgetExtensionId = "AllyAllyQuickSettings";

        private XboxGameBarWidget widget;

        public App()
        {
            InitializeComponent();
            Suspending += OnSuspending;
            UnhandledException += OnUnhandledException;
            WidgetLog.Write("app constructed");
        }

        protected override void OnLaunched(LaunchActivatedEventArgs e)
        {
            // Normal foreground launch (development / debugging only; the
            // package sets AppListEntry="none" so this is not user-facing).
            Frame rootFrame = Window.Current.Content as Frame;
            if (rootFrame == null)
            {
                rootFrame = new Frame();
                rootFrame.NavigationFailed += OnNavigationFailed;
                Window.Current.Content = rootFrame;
            }

            if (rootFrame.Content == null)
            {
                rootFrame.Navigate(typeof(MainPage), null);
            }

            Window.Current.Activate();
        }

        protected override void OnActivated(IActivatedEventArgs args)
        {
            XboxGameBarWidgetActivatedEventArgs widgetArgs = null;

            if (args.Kind == ActivationKind.Protocol)
            {
                IProtocolActivatedEventArgs protocolArgs = args as IProtocolActivatedEventArgs;
                if (protocolArgs != null &&
                    string.Equals(protocolArgs.Uri.Scheme, "ms-gamebarwidget", StringComparison.OrdinalIgnoreCase))
                {
                    widgetArgs = args as XboxGameBarWidgetActivatedEventArgs;
                }
            }

            if (widgetArgs != null && widgetArgs.IsLaunchActivation)
            {
                Frame rootFrame = new Frame();
                rootFrame.NavigationFailed += OnNavigationFailed;
                Window.Current.Content = rootFrame;

                if (string.Equals(widgetArgs.AppExtensionId, WidgetExtensionId, StringComparison.Ordinal))
                {
                    // Retain the widget object for the app's lifetime.
                    WidgetLog.Write("widget activation: creating XboxGameBarWidget");
                    widget = new XboxGameBarWidget(widgetArgs, Window.Current.CoreWindow, rootFrame);
                    WidgetLog.Write("widget activation: navigating to MainPage");
                    rootFrame.Navigate(typeof(MainPage), widget);
                }
            }

            Window.Current.Activate();
        }

        private void OnUnhandledException(object sender, Windows.UI.Xaml.UnhandledExceptionEventArgs e)
        {
            // Game Bar shows its own crash screen and nothing else; log the
            // exception and keep the widget alive so the user sees state
            // (or our error banner) instead of a dead widget.
            WidgetLog.Write("UNHANDLED: " + e.Exception);
            e.Handled = true;
        }

        private void OnNavigationFailed(object sender, NavigationFailedEventArgs e)
        {
            throw new Exception("Failed to load page " + e.SourcePageType.FullName);
        }

        private void OnSuspending(object sender, SuspendingEventArgs e)
        {
            SuspendingDeferral deferral = e.SuspendingOperation.GetDeferral();
            deferral.Complete();
        }
    }
}

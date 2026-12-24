using System;
using System.Threading;
using System.Threading.Tasks;
using Windows.Storage;

namespace AllyAllyWidget
{
    /// <summary>
    /// Append-only diagnostic log in the package LocalFolder
    /// (%LOCALAPPDATA%\Packages\AllyAlly.GameBarWidget_*\LocalState\widget.log).
    /// Game Bar replaces a crashed widget with its own "run into an issue"
    /// screen and shows nothing useful, so breadcrumbs + the unhandled
    /// exception are the only way to see what died.
    /// </summary>
    public static class WidgetLog
    {
        private static readonly SemaphoreSlim Gate = new SemaphoreSlim(1, 1);

        public static void Write(string message)
        {
            string line = DateTimeOffset.Now.ToString("yyyy-MM-dd HH:mm:ss.fff") +
                " " + message + Environment.NewLine;
            // Fire and forget; logging must never crash the widget.
            Task.Run(async () =>
            {
                await Gate.WaitAsync().ConfigureAwait(false);
                try
                {
                    StorageFile file = await ApplicationData.Current.LocalFolder
                        .CreateFileAsync("widget.log", CreationCollisionOption.OpenIfExists)
                        .AsTask().ConfigureAwait(false);
                    await FileIO.AppendTextAsync(file, line).AsTask().ConfigureAwait(false);
                }
                catch
                {
                    // Nothing sensible to do if the log itself fails.
                }
                finally
                {
                    Gate.Release();
                }
            });
        }
    }
}

using System;
using System.Globalization;
using System.IO;
using System.Text;
using System.IO.Pipes;
using System.Threading.Tasks;
using Windows.Data.Json;

namespace AllyAllyWidget
{
    /// <summary>Snapshot of daemon state, as returned by every IPC response.</summary>
    public sealed class DaemonState
    {
        public string Mode;
        public int Spl;
        public int Sppt;
        public int Fppt;
        public bool CustomLimits;
        public int RefreshHz;
        public string ControllerMode;
        public int BatteryLimit;
        public int? BatteryPercent;
        public bool OnAc;
        public double? CpuTempC;
        public double? GpuTempC;
        public string Model;
    }

    /// <summary>The daemon could not be reached (not running, pipe missing,
    /// access denied, or it did not answer in time).</summary>
    public sealed class DaemonUnavailableException : Exception
    {
        public DaemonUnavailableException(string message, Exception inner)
            : base(message, inner)
        {
        }
    }

    /// <summary>The daemon answered, but reported an error.</summary>
    public sealed class DaemonErrorException : Exception
    {
        public DaemonErrorException(string message) : base(message)
        {
        }
    }

    /// <summary>
    /// Client for the ally-ally daemon's named-pipe IPC.
    ///
    /// The daemon (unpackaged Rust process) serves \\.\pipe\ally-ally.
    /// No LOCAL\ prefix: from a packaged app that name is rewritten into
    /// the package's private namespace and never reaches an unpackaged
    /// server. Microsoft's Game Bar "Communicating with desktop
    /// apps" guide additionally requires the daemon to grant access to
    /// Everyone (SECURITY_WORLD_SID_AUTHORITY) plus this package's SID in
    /// the pipe ACL.
    ///
    /// Protocol: newline-delimited JSON, one request per connection.
    /// Connect, send one JSON line, read one JSON line, close.
    /// </summary>
    public static class DaemonClient
    {
        private const string PipeName = "ally-ally";
        private const int ConnectTimeoutMs = 1500;

        public static Task<DaemonState> GetStateAsync()
        {
            return SendAsync("{\"op\":\"get_state\"}");
        }

        public static Task<DaemonState> SetPerfModeAsync(string mode)
        {
            return SendAsync("{\"op\":\"set_perf_mode\",\"mode\":\"" + mode + "\"}");
        }

        public static Task<DaemonState> SetTdpAsync(int splWatts)
        {
            return SendAsync("{\"op\":\"set_tdp\",\"spl\":" +
                splWatts.ToString(CultureInfo.InvariantCulture) + "}");
        }

        public static Task<DaemonState> SetRefreshAsync(int hz)
        {
            return SendAsync("{\"op\":\"set_refresh\",\"hz\":" +
                hz.ToString(CultureInfo.InvariantCulture) + "}");
        }

        public static Task<DaemonState> SetControllerModeAsync(string mode)
        {
            return SendAsync("{\"op\":\"set_controller_mode\",\"mode\":\"" + mode + "\"}");
        }

        public static Task<DaemonState> SetBatteryLimitAsync(int percent)
        {
            return SendAsync("{\"op\":\"set_battery_limit\",\"percent\":" +
                percent.ToString(CultureInfo.InvariantCulture) + "}");
        }

        public static Task<DaemonState> OpenAppAsync()
        {
            return SendAsync("{\"op\":\"open_app\"}");
        }

        private static async Task<DaemonState> SendAsync(string requestJson)
        {
            string responseLine;
            try
            {
                // NamedPipeClientStream.Connect(timeout) blocks, so keep the
                // whole exchange off the UI thread.
                responseLine = await Task.Run(async () =>
                {
                    using (NamedPipeClientStream pipe = new NamedPipeClientStream(
                        ".", PipeName, PipeDirection.InOut, PipeOptions.Asynchronous))
                    {
                        pipe.Connect(ConnectTimeoutMs);

                        // Raw byte I/O: StreamWriter/Reader over the pipe
                        // raced disposal and surfaced as
                        // ObjectDisposedException ("closed pipe").
                        byte[] request = Encoding.UTF8.GetBytes(requestJson + "\n");
                        await pipe.WriteAsync(request, 0, request.Length)
                            .ConfigureAwait(false);
                        await pipe.FlushAsync().ConfigureAwait(false);

                        byte[] buffer = new byte[8192];
                        using (MemoryStream ms = new MemoryStream())
                        {
                            int read;
                            while ((read = await pipe.ReadAsync(buffer, 0, buffer.Length)
                                .ConfigureAwait(false)) > 0)
                            {
                                ms.Write(buffer, 0, read);
                                if (Array.IndexOf(buffer, (byte)'\n', 0, read) >= 0)
                                {
                                    break;
                                }
                            }
                            return Encoding.UTF8.GetString(ms.ToArray()).Trim();
                        }
                    }
                }).ConfigureAwait(false);
            }
            catch (Exception ex) when (
                ex is IOException ||
                ex is TimeoutException ||
                ex is UnauthorizedAccessException ||
                ex is InvalidOperationException)
            {
                throw new DaemonUnavailableException(
                    "Could not reach the ally-ally daemon pipe.", ex);
            }

            if (string.IsNullOrWhiteSpace(responseLine))
            {
                throw new DaemonUnavailableException(
                    "The ally-ally daemon closed the pipe without answering.", null);
            }

            return ParseResponse(responseLine);
        }

        private static DaemonState ParseResponse(string json)
        {
            JsonObject root;
            if (!JsonObject.TryParse(json, out root))
            {
                throw new DaemonErrorException("Unparseable response from daemon: " + json);
            }

            bool ok = root.GetNamedBoolean("ok", false);
            if (!ok)
            {
                throw new DaemonErrorException(
                    root.GetNamedString("error", "Unknown daemon error."));
            }

            IJsonValue stateValue;
            if (!root.TryGetValue("state", out stateValue) ||
                stateValue.ValueType != JsonValueType.Object)
            {
                throw new DaemonErrorException("Daemon response had no state object.");
            }

            JsonObject s = stateValue.GetObject();
            DaemonState state = new DaemonState();
            state.Mode = s.GetNamedString("mode", "");
            state.Spl = (int)s.GetNamedNumber("spl", 0);
            state.Sppt = (int)s.GetNamedNumber("sppt", 0);
            state.Fppt = (int)s.GetNamedNumber("fppt", 0);
            state.CustomLimits = s.GetNamedBoolean("custom_limits", false);
            state.RefreshHz = (int)s.GetNamedNumber("refresh_hz", 0);
            state.ControllerMode = s.GetNamedString("controller_mode", "");
            state.BatteryLimit = (int)s.GetNamedNumber("battery_limit", 100);
            state.BatteryPercent = GetNullableInt(s, "battery_percent");
            state.OnAc = s.GetNamedBoolean("on_ac", false);
            state.CpuTempC = GetNullableDouble(s, "cpu_temp_c");
            state.GpuTempC = GetNullableDouble(s, "gpu_temp_c");
            state.Model = s.GetNamedString("model", "");
            return state;
        }

        private static int? GetNullableInt(JsonObject obj, string key)
        {
            IJsonValue value;
            if (obj.TryGetValue(key, out value) && value.ValueType == JsonValueType.Number)
            {
                return (int)value.GetNumber();
            }
            return null;
        }

        private static double? GetNullableDouble(JsonObject obj, string key)
        {
            IJsonValue value;
            if (obj.TryGetValue(key, out value) && value.ValueType == JsonValueType.Number)
            {
                return value.GetNumber();
            }
            return null;
        }
    }
}

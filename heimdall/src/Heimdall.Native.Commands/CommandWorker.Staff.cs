using System.Collections.Generic;
using System.Globalization;
using Heimdall.Native.Destination;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5-19: the worker's side of the staff page. It fetches an actor's
    /// <c>GET /v1/commands/capabilities/{steamId}</c> when the game thread
    /// asks for one that is missing or older than 30 s. Engine-free.
    /// </summary>
    public sealed partial class CommandWorker
    {
        public readonly StaffBook Staff = new StaffBook();

        /// <summary>Game thread: an actor's capabilities, fetching them when due (never blocks).</summary>
        public bool StaffRead(string steamId, out Dictionary<string, object> json, out string state, out long atMs)
        {
            var wanted = Staff.Read(steamId, UnixNowMs(), out json, out state, out atMs);
            if (wanted)
            {
                _wake.Set();
            }

            return state != null;
        }

        private void FetchStaff()
        {
            if (_client == null)
            {
                return;
            }

            foreach (var steamId in Staff.Due(UnixNowMs()))
            {
                var result = _client.Get("/v1/commands/capabilities/" + steamId);
                var accepted = result.Outcome == BridgeOutcome.Accepted && result.Json != null;
                Staff.Answered(steamId, accepted ? result.Json : null, result.Outcome == BridgeOutcome.Refused, UnixNowMs());
                if (!accepted)
                {
                    Report("staff-caps-failed", "steamId", steamId, "status", result.Status.ToString(CultureInfo.InvariantCulture),
                        "error", result.Field("error"));
                }
            }
        }
    }
}

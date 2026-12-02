using System.Collections.Generic;
using System.Globalization;
using Heimdall.Native.Destination;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5-18: the worker's side of the Welcome page and tutorial. Every join
    /// goes to <c>POST /v1/welcome/join</c> (a retry keeps its joinId, so a lost
    /// reply never costs a first join); every flag change goes to
    /// <c>PUT /v1/welcome/players/{steamId}/tutorial</c>. Engine-free.
    /// </summary>
    public sealed partial class CommandWorker
    {
        public readonly WelcomeBook Welcome = new WelcomeBook();

        /// <summary>Game thread: a player joined this node.</summary>
        public void WelcomeJoined(ulong steamId)
        {
            Welcome.Joined(steamId.ToString(CultureInfo.InvariantCulture), UnixNowMs());
            _wake.Set();
        }

        /// <summary>Any thread: the panel set a player's tutorial flag.</summary>
        public bool WelcomeTutorial(string steamId, string state)
        {
            var queued = Welcome.SetTutorial(steamId, state, UnixNowMs());
            if (queued)
            {
                _wake.Set();
            }

            return queued;
        }

        private void PostWelcome()
        {
            if (_client == null)
            {
                return;
            }

            foreach (var work in Welcome.Due(UnixNowMs()))
            {
                if (work.JoinId != null)
                {
                    var body = new Dictionary<string, object>();
                    body["steamId"] = work.SteamId;
                    body["joinId"] = work.JoinId;
                    var result = _client.Post("/v1/welcome/join", body);
                    Welcome.JoinAnswered(work.SteamId, work.JoinId,
                        result.Outcome == BridgeOutcome.Accepted ? (result.Json ?? new Dictionary<string, object>()) : null,
                        result.Outcome == BridgeOutcome.Refused, UnixNowMs());
                    Report("welcome-join", "steamId", work.SteamId, "status", result.Status.ToString(CultureInfo.InvariantCulture),
                        "firstJoin", result.Field("firstJoin"), "error", result.Field("error"));
                }
                else
                {
                    var json = "{\"state\":\"" + work.Tutorial + "\"}";
                    var result = _client.Request("PUT", "/v1/welcome/players/" + work.SteamId + "/tutorial", json);
                    Welcome.TutorialAnswered(work.SteamId, work.Tutorial, result.Outcome == BridgeOutcome.Accepted,
                        result.Outcome == BridgeOutcome.Refused, UnixNowMs());
                    Report("welcome-tutorial", "steamId", work.SteamId, "state", work.Tutorial,
                        "status", result.Status.ToString(CultureInfo.InvariantCulture), "error", result.Field("error"));
                }
            }
        }
    }
}

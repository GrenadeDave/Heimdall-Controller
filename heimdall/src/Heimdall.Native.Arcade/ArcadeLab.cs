#if HEIMDALL_LAB
using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using Heimdall.Native.Destination;
using Sandbox.Game.GameSystems.BankingAndCurrency;
using Sandbox.Game.World;

namespace Heimdall.Native.Arcade
{
    /// <summary>
    /// Lab only (built with <c>-p:HeimdallLab=true</c>; release builds have none of
    /// this). Drives the A1 live proofs without a connected client:
    /// <c>HEIMDALL_ARCADE_LAB_DIR</c> is polled for <c>*.json</c> requests, each
    /// answered once with <c>*.result.json</c>:
    /// <list type="bullet">
    /// <item><c>{"op":"identity","name":..,"credits":..}</c>: a new identity with a bank account.</item>
    /// <item><c>{"op":"balance","identity":".."}</c>: its credits and the world's bank_seq.</item>
    /// <item><c>{"op":"order","steam":..,"identity":..,"kind":"buy|sell","tokens":..}</c>:
    /// one order through the real banking lane.</item>
    /// <item><c>{"op":"slot","steam":..,"slotOp":"games|snake.start|snake.finish","args":{..}}</c>:
    /// the panel's games slot, called from a worker thread (A2).</item>
    /// <item><c>{"op":"snake-log","seed":".."}</c>: an honest client log of a run with no turns (A2).</item>
    /// <item><c>{"op":"run-log","game":"tower_drop|uranium_rush","seed":"..","mode":"honest|bot"}</c>: a client log (A3).</item>
    /// </list>
    /// </summary>
    internal sealed class ArcadeLab
    {
        private readonly string _dir;
        private readonly BankingLane _lane;
        private readonly IBank _bank;
        private readonly IWorldSeq _seq;
        private readonly Action<string, string[]> _log;
        private readonly HashSet<string> _seen = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        private long _frames;

        private ArcadeLab(string dir, BankingLane lane, IBank bank, IWorldSeq seq, Action<string, string[]> log)
        {
            _dir = dir;
            _lane = lane;
            _bank = bank;
            _seq = seq;
            _log = log;
        }

        public static ArcadeLab Create(BankingLane lane, IBank bank, IWorldSeq seq, Action<string, string[]> log)
        {
            var dir = Environment.GetEnvironmentVariable("HEIMDALL_ARCADE_LAB_DIR");
            if (string.IsNullOrEmpty(dir) || lane == null)
            {
                return null;
            }

            Directory.CreateDirectory(dir);
            log("arcade-lab", new[] { "dir", dir });
            return new ArcadeLab(dir, lane, bank, seq, log);
        }

        /// <summary>Game thread, after the world is loaded.</summary>
        public void Tick()
        {
            if (++_frames % 30 != 0)
            {
                return;
            }

            foreach (var path in Directory.GetFiles(_dir, "*.json"))
            {
                // A request answered by an earlier boot is never run again: the
                // folder outlives the process, the in-memory set does not.
                if (path.EndsWith(".result.json", StringComparison.OrdinalIgnoreCase) || !_seen.Add(path)
                    || File.Exists(Path.ChangeExtension(path, ".result.json")))
                {
                    continue;
                }

                Dictionary<string, object> request;
                try
                {
                    request = BridgeClient.Serializer().DeserializeObject(File.ReadAllText(path)) as Dictionary<string, object>;
                }
                catch (Exception)
                {
                    _seen.Remove(path);
                    continue;
                }

                var result = Path.ChangeExtension(path, ".result.json");
                try
                {
                    Run(request, result);
                }
                catch (Exception error)
                {
                    Write(result, new Dictionary<string, object> { { "ok", false }, { "error", error.GetType().Name + ": " + error.Message } });
                }
            }
        }

        private void Run(Dictionary<string, object> request, string result)
        {
            var op = Convert.ToString(request["op"], CultureInfo.InvariantCulture);
            if (op == "identity")
            {
                var identity = MySession.Static.Players.CreateNewIdentity(Convert.ToString(request["name"], CultureInfo.InvariantCulture), null, null);
                var credits = Convert.ToInt64(request["credits"], CultureInfo.InvariantCulture);
                MyBankingSystem.Static.CreateAccount(identity.IdentityId, credits);
                _log("arcade-lab-identity", new[] { "identity", identity.IdentityId.ToString(CultureInfo.InvariantCulture) });
                Write(result, Balance(identity.IdentityId));
                return;
            }

            if (op == "slot")
            {
                // The panel's games slot, called the way the panel calls it: from a worker thread.
                var slot = AppDomain.CurrentDomain.GetData(ArcadeGames.Slot) as Func<string, string, IDictionary<string, object>, IDictionary<string, object>>;
                if (slot == null)
                {
                    Write(result, new Dictionary<string, object> { { "ok", false }, { "error", "no-slot" } });
                    return;
                }

                var steam = Convert.ToString(request["steam"], CultureInfo.InvariantCulture);
                var slotOp = Convert.ToString(request["slotOp"], CultureInfo.InvariantCulture);
                object raw;
                var args = request.TryGetValue("args", out raw) ? raw as Dictionary<string, object> : null;
                System.Threading.ThreadPool.QueueUserWorkItem(delegate
                {
                    try
                    {
                        Write(result, new Dictionary<string, object>(slot(steam, slotOp, args)));
                    }
                    catch (Exception error)
                    {
                        Write(result, new Dictionary<string, object> { { "ok", false }, { "error", error.GetType().Name + ": " + error.Message } });
                    }
                });
                return;
            }

            if (op == "snake-log")
            {
                // A client's honest run with no turns: the snake goes straight until it hits a wall.
                var recorder = new SnakeRecorder(Convert.ToString(request["seed"], CultureInfo.InvariantCulture));
                while (!recorder.Sim.Ended && recorder.Sim.TickCount < SnakeSim.MaxTicks)
                {
                    recorder.Tick();
                }

                Write(result, new Dictionary<string, object>
                {
                    { "ok", recorder.Sim.Ended }, { "log", recorder.Finish() }, { "score", recorder.Sim.Score }, { "ticks", recorder.Sim.EndTick }
                });
                return;
            }

            if (op == "run-log")
            {
                Write(result, RunLog(Convert.ToString(request["game"], CultureInfo.InvariantCulture),
                    Convert.ToString(request["seed"], CultureInfo.InvariantCulture), Convert.ToString(request["mode"], CultureInfo.InvariantCulture)));
                return;
            }

            var id = long.Parse(Convert.ToString(request["identity"], CultureInfo.InvariantCulture), NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture);
            if (op == "balance")
            {
                Write(result, Balance(id));
                return;
            }

            if (op == "order")
            {
                var kind = Convert.ToString(request["kind"], CultureInfo.InvariantCulture);
                var tokens = Convert.ToInt64(request["tokens"], CultureInfo.InvariantCulture);
                var steam = Convert.ToString(request["steam"], CultureInfo.InvariantCulture);
                _lane.Order(BankingLane.NewRequestId(), steam, id, kind, tokens, delegate(bool ok, string text)
                {
                    // Worker thread: the balance is read on the next lab request.
                    Write(result, new Dictionary<string, object> { { "ok", ok }, { "text", text }, { "state", _lane.State }, { "worldBankSeq", _lane.WorldSeq } });
                });
                return;
            }

            Write(result, new Dictionary<string, object> { { "ok", false }, { "error", "unknown-op" } });
        }

        /// <summary>
        /// A3: a client's log for a replayed game. Tower Drop: one row, then a miss (10 points).
        /// Uranium Rush: <c>bot</c> is the instant chase bot (flagged perfect-play), <c>honest</c>
        /// the same aim 15 ticks (250 ms) late.
        /// </summary>
        private static Dictionary<string, object> RunLog(string game, string seed, string mode)
        {
            if (game == "tower_drop")
            {
                var tower = new TowerDropRecorder(seed);
                // Land row 0 at column 0, then drop row 1 once it has moved fully off it (a miss).
                TowerMiss(tower);
                while (!tower.Sim.Ended)
                {
                    tower.Tick();
                }

                return new Dictionary<string, object> { { "ok", true }, { "log", tower.Finish() }, { "score", tower.Sim.Score }, { "ticks", tower.Sim.EndTick } };
            }

            if (game == "uranium_rush")
            {
                var rush = new UraniumRushRecorder(seed);
                var seen = new Queue<int>();
                var delay = mode == "bot" ? 0 : 15;
                while (!rush.Sim.Ended)
                {
                    seen.Enqueue(UraniumRushVerifier.ChaseSpeed(rush.Sim));
                    rush.SetVelocity(seen.Count > delay ? seen.Dequeue() : 0);
                    rush.Tick();
                }

                return new Dictionary<string, object> { { "ok", true }, { "log", rush.Finish() }, { "score", rush.Sim.Score }, { "ticks", rush.Sim.EndTick } };
            }

            return new Dictionary<string, object> { { "ok", false }, { "error", "unknown-game" } };
        }

        /// <summary>Tower Drop: land row 0 at column 0, then drop row 1 from column 4 (a miss): 10 points.</summary>
        internal static void TowerMiss(TowerDropRecorder tower)
        {
            while (!(tower.Sim.X == 0 && !tower.Sim.MovesNextTick))
            {
                tower.Tick();
            }

            tower.Drop();
            tower.Tick();
            while (tower.Sim.X != 4)
            {
                tower.Tick();
            }

            tower.Drop();
        }
        private Dictionary<string, object> Balance(long identity)
        {
            long balance;
            var known = _bank.TryGetBalance(identity, out balance);
            return new Dictionary<string, object>
            {
                { "ok", known }, { "identity", identity.ToString(CultureInfo.InvariantCulture) }, { "credits", balance },
                { "worldBankSeq", _seq.Read() }, { "state", _lane.State }, { "savedBankSeq", _lane.SavedSeq }
            };
        }

        private static void Write(string path, Dictionary<string, object> body)
        {
            File.WriteAllText(path + ".tmp", BridgeClient.Serializer().Serialize(body), new UTF8Encoding(false));
            if (File.Exists(path))
            {
                File.Delete(path);
            }

            File.Move(path + ".tmp", path);
        }
    }
}
#endif

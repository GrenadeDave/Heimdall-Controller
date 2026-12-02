using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Globalization;
using System.Threading;
using HeimdallClient;

namespace Heimdall.Native.Panel
{
    /// <summary>
    /// L7-14: games.start, games.log and games.finish for the real-time games
    /// (PanelRuns.cs). L8's slot blocks on the Controller (up to 8 s), so it is
    /// called on a pool thread; the answer comes back to the game thread through
    /// <see cref="_gameThread"/>, drained in the tick.
    /// </summary>
    public sealed partial class PanelPlugin
    {
        private readonly RunUploads _uploads = new RunUploads();
        private readonly ConcurrentQueue<Action> _gameThread = new ConcurrentQueue<Action>();

        private void DrainGameThread()
        {
            Action work;
            for (var i = 0; i < 32 && _gameThread.TryDequeue(out work); i++)
            {
                try
                {
                    work();
                }
                catch (Exception error)
                {
                    _report.Write("step-error", "step", "runs-answer", "error", error.GetType().Name, "message", error.Message);
                }
            }
        }

        /// <summary>True when the op was a run op and has been answered or handed to L8's slot.</summary>
        private bool HandleRun(Inbound message, uint sequence, string op, string[] args, long admittedAt)
        {
            if (op != HeimdallPanelMessage.OpGamesStart && op != HeimdallPanelMessage.OpGamesLog && op != HeimdallPanelMessage.OpGamesFinish)
            {
                return false;
            }

            if (op == HeimdallPanelMessage.OpGamesLog)
            {
                _gate.Done(message.Sender);
                int received, parts;
                var refusal = _uploads.Accept(message.Sender, args, NowMs(), out received, out parts);
                Respond(message, sequence, refusal == null
                    ? new PanelResponse { Op = op, Status = HeimdallPanelMessage.StatusOk, Text = string.Empty, Meta = "run=" + args[0] + ";part=" + N(received) + ";parts=" + N(parts) }
                    : new PanelResponse { Op = op, Status = "refused", Text = "The run's log did not arrive in one piece; play it again.", Meta = "reason=" + refusal },
                    // Each part's ok is not written to the report (a run can send many), except in the lab, whose checks read it.
                    refusal == null && !message.Lab);
                return true;
            }

            var slot = AppDomain.CurrentDomain.GetData(RunWire.GamesSlot) as Func<string, string, IDictionary<string, object>, IDictionary<string, object>>;
            if (slot == null)
            {
                _gate.Done(message.Sender);
                Respond(message, sequence, new PanelResponse { Op = op, Status = "unavailable", Text = "The arcade is not running on this server.", Meta = "reason=no-arcade" });
                return true;
            }

            var steam = message.Sender.ToString(CultureInfo.InvariantCulture);
            string slotOp;
            var request = new Dictionary<string, object>();
            string game = null;
            if (op == HeimdallPanelMessage.OpGamesStart)
            {
                game = args != null && args.Length == 1 ? args[0] : null;
                if (!RunWire.RealTime(game))
                {
                    _gate.Done(message.Sender);
                    Respond(message, sequence, new PanelResponse { Op = op, Status = "refused", Text = "That game does not play on the panel's screen.", Meta = "reason=no-game" });
                    return true;
                }

                slotOp = "run.start";
                request["game"] = game;
                request["requestId"] = RunWire.RequestId();
            }
            else
            {
                var run = args != null && args.Length == 1 ? args[0] : null;
                var log = RunWire.ValidRun(run) ? _uploads.Take(message.Sender, run) : null;
                if (log == null)
                {
                    _gate.Done(message.Sender);
                    Respond(message, sequence, new PanelResponse { Op = op, Status = "refused", Text = "The run's log did not arrive in one piece; play it again.", Meta = "reason=no-log" });
                    return true;
                }

                slotOp = "run.finish";
                request["run"] = run;
                request["log"] = log;
                request["requestId"] = RunWire.RequestId();
            }

            _report.Write("run-request", "sender", Id(message.Sender), "op", slotOp, "game", game ?? string.Empty, "logChars", request.ContainsKey("log") ? ((string)request["log"]).Length : 0);
            ThreadPool.QueueUserWorkItem(delegate
            {
                IDictionary<string, object> answer = null;
                string failure = null;
                try
                {
                    answer = slot(steam, slotOp, request);
                }
                catch (Exception error)
                {
                    failure = error.GetType().Name + ": " + error.Message;
                }

                _gameThread.Enqueue(delegate
                {
                    _gate.Done(message.Sender);
                    if (failure != null)
                    {
                        _report.Write("step-error", "step", "runs-slot", "error", failure);
                    }

                    if (_gate.Expired(op, admittedAt, NowMs()))
                    {
                        _report.Write("request-expired", "sender", Id(message.Sender), "sequence", (long)sequence, "op", op);
                        return;
                    }

                    Respond(message, sequence, op == HeimdallPanelMessage.OpGamesStart ? RunWire.Started(game, answer) : RunWire.Finished(answer));
                });
            });
            return true;
        }
    }
}

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Text;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// Game-update timing for the CPU planner's benchmarks and the status page.
    ///
    ///   HEIMDALL_BACKUP_FRAMES  NDJSON file to append to (off when unset)
    ///
    /// Plugin Update runs once per game update, so the time between two calls
    /// is one frame: about 16.7 ms when the server keeps up, more when a tick
    /// overruns. Every 10 s one line is appended with that window's frame
    /// count and p50, p95, p99 and max frame time (ms), and how many frames
    /// took over 50 ms. The cost on the game thread is one list append per
    /// frame and one sort of about 600 numbers every 10 s.
    /// </summary>
    public sealed partial class BackupPlugin
    {
        private const double FrameWindowMs = 10000;
        private string _framesPath;
        private readonly Stopwatch _frameClock = Stopwatch.StartNew();
        private readonly List<double> _frames = new List<double>(1024);
        private double _lastFrame = -1;
        private double _windowStart;
        private bool _framesFailed;

        private void InitFrames()
        {
            _framesPath = Environment.GetEnvironmentVariable("HEIMDALL_BACKUP_FRAMES");
        }

        private void FrameStep()
        {
            if (_framesPath == null || _framesFailed) return;
            double now = _frameClock.Elapsed.TotalMilliseconds;
            if (_lastFrame >= 0) _frames.Add(now - _lastFrame);
            else _windowStart = now;
            _lastFrame = now;
            if (now - _windowStart < FrameWindowMs || _frames.Count == 0) return;
            _windowStart = now;
            try
            {
                _frames.Sort();
                Func<double, double> at = q => _frames[Math.Min(_frames.Count - 1, (int)Math.Floor(q * _frames.Count))];
                int over50 = 0;
                foreach (double frame in _frames) if (frame > 50) over50++;
                var line = new StringBuilder(160);
                line.Append("{\"unixMs\":").Append(DateTimeOffset.UtcNow.ToUnixTimeMilliseconds().ToString(CultureInfo.InvariantCulture));
                line.Append(",\"frames\":").Append(_frames.Count.ToString(CultureInfo.InvariantCulture));
                foreach (var pair in new[] { Tuple.Create("p50", 0.50), Tuple.Create("p95", 0.95), Tuple.Create("p99", 0.99) })
                {
                    line.Append(",\"").Append(pair.Item1).Append("Ms\":").Append(Math.Round(at(pair.Item2), 2).ToString(CultureInfo.InvariantCulture));
                }

                line.Append(",\"maxMs\":").Append(Math.Round(_frames[_frames.Count - 1], 2).ToString(CultureInfo.InvariantCulture));
                line.Append(",\"over50\":").Append(over50.ToString(CultureInfo.InvariantCulture)).Append("}\n");
                File.AppendAllText(_framesPath, line.ToString());
            }
            catch (Exception error)
            {
                _framesFailed = true;
                Event("frames-off", "error", Describe(error));
            }
            finally
            {
                _frames.Clear();
            }
        }
    }
}

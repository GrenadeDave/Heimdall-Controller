using System.Collections.Generic;
using System.Diagnostics;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// Wall time between consecutive plugin Update() calls. The plugin is updated
    /// once per simulation frame, so each interval is one whole frame: the engine's
    /// own work (entity add, physics, save) plus ours. The maximum interval in an
    /// op's window is the longest single-frame stall that op caused.
    /// </summary>
    internal sealed class FrameMeter
    {
        private readonly Stopwatch _clock = Stopwatch.StartNew();
        private double _last = -1;
        private List<double> _window;

        public void Tick()
        {
            double now = _clock.Elapsed.TotalMilliseconds;
            if (_last >= 0 && _window != null) _window.Add(now - _last);
            _last = now;
        }

        public void Begin()
        {
            _window = new List<double>();
        }

        public Dictionary<string, object> End()
        {
            List<double> frames = _window ?? new List<double>();
            _window = null;
            double max = 0, sum = 0;
            int over50 = 0, over100 = 0, over1000 = 0;
            foreach (double frame in frames)
            {
                if (frame > max) max = frame;
                sum += frame;
                if (frame > 50) over50++;
                if (frame > 100) over100++;
                if (frame > 1000) over1000++;
            }

            var sorted = new List<double>(frames);
            sorted.Sort();
            var top = new List<object>();
            for (int i = sorted.Count - 1; i >= 0 && top.Count < 5; i--) top.Add(System.Math.Round(sorted[i], 2));
            return new Dictionary<string, object>
            {
                { "frames", frames.Count },
                { "maxFrameMs", max },
                { "medianFrameMs", sorted.Count == 0 ? 0 : sorted[sorted.Count / 2] },
                { "sumMs", sum },
                { "framesOver50ms", over50 },
                { "framesOver100ms", over100 },
                { "framesOver1000ms", over1000 },
                { "slowestFramesMs", top },
            };
        }
    }
}

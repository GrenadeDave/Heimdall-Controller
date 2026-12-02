using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;

namespace Heimdall.Native.Panel
{
    /// <summary>
    /// The plugin's NDJSON report and the lab inject directory, both on one
    /// background thread, so the game tick does no file I/O. The report is
    /// rotated past 16 MB, keeping one older copy.
    /// </summary>
    internal sealed class PanelReport : IDisposable
    {
        private const long MaxReportBytes = 16L * 1024 * 1024;
        private const int MaxQueued = 512;
        private readonly string _path;
        private readonly string _injectDir;
        private readonly object _gate = new object();
        private readonly Queue<string> _lines = new Queue<string>();
        private readonly Queue<Dictionary<string, object>> _injected = new Queue<Dictionary<string, object>>();
        private readonly JavaScriptSerializer _json = new JavaScriptSerializer();
        private readonly Thread _thread;
        private volatile bool _stopping;
        private int _dropped;

        public PanelReport(string path, string injectDir)
        {
            _path = string.IsNullOrEmpty(path) ? null : path;
            _injectDir = string.IsNullOrEmpty(injectDir) ? null : injectDir;
            if (_path == null && _injectDir == null)
            {
                return;
            }

            _thread = new Thread(Run) { IsBackground = true, Name = "heimdall-panel-io" };
            _thread.Start();
        }

        public bool LabInject
        {
            get { return _injectDir != null; }
        }

        /// <summary>Never blocks: a full queue drops the line and counts it.</summary>
        public void Write(string name, params object[] pairs)
        {
            if (_path == null)
            {
                return;
            }

            var entry = new Dictionary<string, object>();
            entry["at"] = DateTime.UtcNow.ToString("o", CultureInfo.InvariantCulture);
            entry["event"] = name;
            for (var i = 0; i + 1 < pairs.Length; i += 2)
            {
                entry[Convert.ToString(pairs[i], CultureInfo.InvariantCulture)] = pairs[i + 1];
            }

            string line;
            try
            {
                line = _json.Serialize(entry);
            }
            catch (Exception error)
            {
                line = "{\"event\":\"report-error\",\"error\":\"" + error.GetType().Name + "\"}";
            }

            lock (_gate)
            {
                if (_lines.Count >= MaxQueued)
                {
                    _dropped++;
                    return;
                }

                _lines.Enqueue(line);
            }
        }

        public bool TryTakeInjected(out Dictionary<string, object> entry)
        {
            lock (_gate)
            {
                if (_injected.Count > 0)
                {
                    entry = _injected.Dequeue();
                    return true;
                }
            }

            entry = null;
            return false;
        }

        private void Run()
        {
            while (!_stopping)
            {
                try
                {
                    Flush();
                    PollInject();
                }
                catch (Exception)
                {
                    // Reporting must never take the server down.
                }

                Thread.Sleep(250);
            }

            try
            {
                Flush();
            }
            catch (Exception)
            {
            }
        }

        private void Flush()
        {
            if (_path == null)
            {
                return;
            }

            var batch = new StringBuilder();
            int dropped;
            lock (_gate)
            {
                while (_lines.Count > 0)
                {
                    batch.Append(_lines.Dequeue()).Append('\n');
                }

                dropped = _dropped;
                _dropped = 0;
            }

            if (dropped > 0)
            {
                batch.Append("{\"event\":\"report-dropped\",\"count\":").Append(dropped.ToString(CultureInfo.InvariantCulture)).Append("}\n");
            }

            if (batch.Length == 0)
            {
                return;
            }

            var info = new FileInfo(_path);
            if (info.Exists && info.Length > MaxReportBytes)
            {
                var old = _path + ".1";
                if (File.Exists(old)) File.Delete(old);
                File.Move(_path, old);
            }

            File.AppendAllText(_path, batch.ToString(), new UTF8Encoding(false));
        }

        /// <summary>Lab only: <c>NNN.json</c> files, taken in name order and deleted once read.</summary>
        private void PollInject()
        {
            if (_injectDir == null || !Directory.Exists(_injectDir))
            {
                return;
            }

            var files = Directory.GetFiles(_injectDir, "*.json");
            Array.Sort(files, StringComparer.Ordinal);
            foreach (var file in files)
            {
                Dictionary<string, object> entry = null;
                try
                {
                    var text = File.ReadAllText(file);
                    if (text.Length <= 16384)
                    {
                        entry = _json.Deserialize<Dictionary<string, object>>(text);
                    }
                }
                catch (Exception)
                {
                    entry = null;
                }

                try
                {
                    File.Delete(file);
                }
                catch (Exception)
                {
                    continue;
                }

                if (entry == null)
                {
                    Write("lab-inject-refused", "file", Path.GetFileName(file));
                    continue;
                }

                entry["file"] = Path.GetFileName(file);
                lock (_gate)
                {
                    if (_injected.Count < 64)
                    {
                        _injected.Enqueue(entry);
                    }
                }
            }
        }

        public void Dispose()
        {
            _stopping = true;
            if (_thread != null)
            {
                _thread.Join(2000);
            }
        }
    }
}

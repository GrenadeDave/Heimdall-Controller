using System;
using System.Globalization;
using System.IO;
using System.Threading;
using Sandbox.Game.World;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// The sun direction for the Controller's Atlas view (<c>--atlas-sun</c>,
    /// <c>--lobby-sun</c>), so every server's sky can follow one sun.
    ///
    ///   HEIMDALL_BACKUP_SUN        file to keep current (off when unset)
    ///   HEIMDALL_BACKUP_SUN_WORLD  the world ID the Controller expects (the plan's world,
    ///                             or the Atlas lobby's): [A-Za-z0-9_-], at most 64
    ///
    /// Every 5 s the direction is read on the game thread and written off it as
    /// {"worldId","observedAtUnixMs","direction":[x,y,z]}, replacing the file whole.
    /// The production home of what the lab Probe plugin did (SunObservation.cs).
    /// </summary>
    public sealed partial class BackupPlugin
    {
        private string _sunPath;
        private string _sunWorld;
        private long _sunNextMs;
        private int _sunWriting;
        private bool _sunFailed;

        private void InitSun()
        {
            string path = Environment.GetEnvironmentVariable("HEIMDALL_BACKUP_SUN");
            string world = Environment.GetEnvironmentVariable("HEIMDALL_BACKUP_SUN_WORLD");
            if (string.IsNullOrWhiteSpace(path) || string.IsNullOrEmpty(world) || world.Length > 64) return;
            foreach (char c in world)
            {
                if (!((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == '-' || c == '_'))
                {
                    Event("sun-off", "reason", "HEIMDALL_BACKUP_SUN_WORLD has characters other than [A-Za-z0-9_-]");
                    return;
                }
            }

            _sunPath = path;
            _sunWorld = world;
        }

        private void SunStep()
        {
            if (_sunPath == null || _sunFailed) return;
            long now = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
            if (now < _sunNextMs || Volatile.Read(ref _sunWriting) != 0) return;
            _sunNextMs = now + 5000;

            // Read Keen's direction on the game thread; serialize and write off it.
            var direction = MySector.SunProperties.SunDirectionNormalized;
            float lengthSquared = direction.LengthSquared();
            if (!(lengthSquared > 0.99f && lengthSquared < 1.01f)) return;

            string path = _sunPath;
            string world = _sunWorld;
            Interlocked.Exchange(ref _sunWriting, 1);
            ThreadPool.QueueUserWorkItem(_ =>
            {
                try
                {
                    string content = string.Format(CultureInfo.InvariantCulture,
                        "{{\"worldId\":\"{0}\",\"observedAtUnixMs\":{1},\"direction\":[{2:R},{3:R},{4:R}]}}",
                        world, now, direction.X, direction.Y, direction.Z);
                    Vault.WriteAtomic(path, content);
                }
                catch (Exception error)
                {
                    // One message, then off for this boot: never a log line every 5 s.
                    _sunFailed = true;
                    Event("sun-off", "error", Describe(error));
                }
                finally
                {
                    Interlocked.Exchange(ref _sunWriting, 0);
                }
            });
        }
    }
}

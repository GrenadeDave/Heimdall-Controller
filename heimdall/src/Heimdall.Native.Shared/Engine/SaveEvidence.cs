using System;
using System.Globalization;
using System.IO;
using System.Reflection;
using System.Text;

namespace Heimdall.Native.Shared.Engine
{
    public enum SaveDurability
    {
        /// <summary>The engine is still writing, or the world file predates the save.</summary>
        NotYet,

        /// <summary>The save is on disk and shows the expected entity state.</summary>
        Durable,

        /// <summary>The save finished on disk and contradicts the expected state.</summary>
        Contradicted
    }

    /// <summary>
    /// The shared rule for "a save happened" (L1, adopted by L2 and L4).
    ///
    /// <c>MySession.OnSaved(true)</c> fires when the in-memory snapshot is taken;
    /// the world is then written on another thread, for seconds (25 s under load
    /// in the L1 live lab). A process that dies in between loses that save. Live
    /// slice C lost a transferred grid that way. A receipt that claims a save may
    /// be written only once <see cref="Check"/> returns <see cref="SaveDurability.Durable"/>:
    ///
    ///   1. the engine reports no save in progress (<see cref="EngineSaving"/>), and
    ///   2. a complete <c>SANDBOX_0_0_0_.sbs</c>, rewritten after the save began,
    ///      contains (or no longer contains) the entity the receipt is about.
    ///
    /// The engine probe uses reflection only, so this file compiles without the
    /// engine (the offline verifiers build it with the framework csc, C# 5). If
    /// the probe cannot be resolved, <see cref="EngineSaving"/> is always true:
    /// nothing is ever durable on an unpinned build (fail closed).
    /// </summary>
    public static class SaveEvidence
    {
        public const string SectorFile = "SANDBOX_0_0_0_.sbs";
        public const string SectorRootClose = "</MyObjectBuilder_Sector>";
        public const long MaxSectorBytes = 512L * 1024 * 1024;

        /// <summary>The build the probe was proven on (App Version, Sandbox.Game.dll SHA-256).</summary>
        public const string PinnedAppVersion = "01_211_019";
        public const string PinnedSandboxGameSha256 = "bb2966fcd557ffefa9ab061b8971dbd8129e3244aa29c1feda0f750d9d41d6f2";

        public const string AsyncSavingType = "Sandbox.Game.Screens.Helpers.MyAsyncSaving, Sandbox.Game";
        public const string AsyncSavingProperty = "InProgress";
        public const string SessionType = "Sandbox.Game.World.MySession, Sandbox.Game";
        public const string SessionStaticProperty = "Static";
        public const string SnapshotField = "m_isSnapshotSaveInProgress";

        private static readonly object ProbeGate = new object();
        private static bool _probed;
        private static PropertyInfo _asyncInProgress;
        private static PropertyInfo _sessionStatic;
        private static FieldInfo _snapshotFlag;

        /// <summary>True when both engine save flags were resolved on this build.</summary>
        public static bool Observable
        {
            get
            {
                Probe();
                return _asyncInProgress != null && _sessionStatic != null && _snapshotFlag != null;
            }
        }

        /// <summary>
        /// Any thread: true while the engine is writing a save, or when that cannot
        /// be observed. Reads two booleans; never blocks.
        /// </summary>
        public static bool EngineSaving()
        {
            if (!Observable)
            {
                return true;
            }

            try
            {
                if ((bool)_asyncInProgress.GetValue(null, null))
                {
                    return true;
                }

                var session = _sessionStatic.GetValue(null, null);
                return session == null || (bool)_snapshotFlag.GetValue(session);
            }
            catch (Exception)
            {
                return true;
            }
        }

        private static void Probe()
        {
            lock (ProbeGate)
            {
                if (_probed)
                {
                    return;
                }

                _probed = true;
                try
                {
                    var asyncSaving = Type.GetType(AsyncSavingType, false);
                    var session = Type.GetType(SessionType, false);
                    if (asyncSaving != null)
                    {
                        _asyncInProgress = asyncSaving.GetProperty(AsyncSavingProperty, BindingFlags.Static | BindingFlags.Public | BindingFlags.NonPublic);
                    }

                    if (session != null)
                    {
                        _sessionStatic = session.GetProperty(SessionStaticProperty, BindingFlags.Static | BindingFlags.Public | BindingFlags.NonPublic);
                        _snapshotFlag = session.GetField(SnapshotField, BindingFlags.Instance | BindingFlags.NonPublic);
                        if (_snapshotFlag != null && _snapshotFlag.FieldType != typeof(bool))
                        {
                            _snapshotFlag = null;
                        }
                    }

                    if (_asyncInProgress != null && _asyncInProgress.PropertyType != typeof(bool))
                    {
                        _asyncInProgress = null;
                    }
                }
                catch (Exception)
                {
                    _asyncInProgress = null;
                    _sessionStatic = null;
                    _snapshotFlag = null;
                }
            }
        }

        /// <summary>
        /// Worker thread. Reads the sector file; never touches the engine.
        /// <paramref name="engineSaving"/> is the caller's <see cref="EngineSaving"/>
        /// (or a test double).
        /// </summary>
        public static SaveDurability Check(
            string worldDirectory,
            long entityId,
            bool expectPresent,
            DateTime saveBeganUtc,
            bool engineSaving,
            out string detail)
        {
            return Check(worldDirectory, new[] { entityId }, expectPresent, saveBeganUtc, engineSaving, out detail);
        }

        /// <summary>
        /// The same rule for a group: every entity must be present (or every one
        /// absent). A mixed result is a contradiction.
        /// </summary>
        public static SaveDurability Check(
            string worldDirectory,
            long[] entityIds,
            bool expectPresent,
            DateTime saveBeganUtc,
            bool engineSaving,
            out string detail)
        {
            detail = string.Empty;
            if (engineSaving)
            {
                detail = "engine-saving";
                return SaveDurability.NotYet;
            }

            if (string.IsNullOrEmpty(worldDirectory) || entityIds == null || entityIds.Length == 0)
            {
                detail = "no-world-or-entities";
                return SaveDurability.NotYet;
            }

            var path = Path.Combine(worldDirectory, SectorFile);
            var file = new FileInfo(path);
            if (!file.Exists)
            {
                detail = "sector-missing";
                return SaveDurability.NotYet;
            }

            // A one-second allowance covers file-time resolution only.
            if (file.LastWriteTimeUtc < saveBeganUtc.AddSeconds(-1))
            {
                detail = "sector-predates-save:" + file.LastWriteTimeUtc.ToString("o", CultureInfo.InvariantCulture);
                return SaveDurability.NotYet;
            }

            if (file.Length > MaxSectorBytes)
            {
                detail = "sector-too-large";
                return SaveDurability.NotYet;
            }

            string text;
            try
            {
                using (var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read))
                using (var reader = new StreamReader(stream, new UTF8Encoding(false)))
                {
                    text = reader.ReadToEnd();
                }
            }
            catch (IOException error)
            {
                detail = "sector-busy:" + error.GetType().Name;
                return SaveDurability.NotYet;
            }

            if (text.IndexOf(SectorRootClose, StringComparison.Ordinal) < 0)
            {
                detail = "sector-incomplete";
                return SaveDurability.NotYet;
            }

            var present = 0;
            foreach (var entityId in entityIds)
            {
                var tag = "<EntityId>" + entityId.ToString(CultureInfo.InvariantCulture) + "</EntityId>";
                if (text.IndexOf(tag, StringComparison.Ordinal) >= 0)
                {
                    present++;
                }
            }

            detail = "present=" + present.ToString(CultureInfo.InvariantCulture) + "/" + entityIds.Length.ToString(CultureInfo.InvariantCulture) +
                     ";bytes=" + file.Length.ToString(CultureInfo.InvariantCulture) +
                     ";written=" + file.LastWriteTimeUtc.ToString("o", CultureInfo.InvariantCulture);
            var expected = expectPresent ? entityIds.Length : 0;
            return present == expected ? SaveDurability.Durable : SaveDurability.Contradicted;
        }
    }
}

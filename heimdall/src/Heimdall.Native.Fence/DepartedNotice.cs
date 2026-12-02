using System;
using System.Collections.Generic;

namespace Heimdall.Native.Fence
{
    /// <summary>
    /// L1-13: tells L2's backup plugin that grids have left this server whole, so a
    /// player can't restore, here, an archive of a ship that now lives on another
    /// server (the restore is refused with <c>original-departed</c>).
    ///
    /// Slot (published by Heimdall.Native.Backup, L2-13):
    ///   heimdall.backup.v1.departed  Action&lt;long[] entityIds, string toNode&gt;
    ///
    /// Called by the transfer source once the destination has saved the grids
    /// (DestinationSaved, the commit point) and the source copy has been closed.
    /// Only grids: a parked-character transfer is not a grid and is not called.
    /// Best effort: an absent slot, a wrong type or a throwing slot is reported and
    /// never stops the transfer. Engine-free, so it is tested offline.
    /// </summary>
    public static class DepartedNotice
    {
        public const string Slot = "heimdall.backup.v1.departed";

        /// <summary>Outcomes, as reported in the <c>source-departed</c> event.</summary>
        public const string Called = "called";
        public const string Absent = "slot-absent";
        public const string WrongType = "slot-wrong-type";
        public const string Empty = "no-grids";
        public const string Failed = "slot-failed";

        /// <summary>
        /// The distinct, non-zero ids, in order. The slot gets a copy, so a slot that
        /// keeps or changes the array can't touch the caller's members.
        /// </summary>
        public static long[] Ids(long[] members)
        {
            var seen = new HashSet<long>();
            var ids = new List<long>();
            if (members != null)
            {
                foreach (var id in members)
                {
                    if (id != 0 && seen.Add(id))
                    {
                        ids.Add(id);
                    }
                }
            }

            return ids.ToArray();
        }

        /// <summary>
        /// Calls the slot that <paramref name="slot"/> returns (normally
        /// <c>AppDomain.CurrentDomain.GetData(Slot)</c>). Never throws. Returns the
        /// outcome; <paramref name="error"/> names the exception type on a failure.
        /// </summary>
        public static string Notify(Func<object> slot, long[] members, string toNode, out string error)
        {
            error = string.Empty;
            try
            {
                var ids = Ids(members);
                if (ids.Length == 0)
                {
                    return Empty;
                }

                var value = slot == null ? null : slot();
                if (value == null)
                {
                    return Absent;
                }

                var departed = value as Action<long[], string>;
                if (departed == null)
                {
                    return WrongType;
                }

                departed(ids, toNode ?? string.Empty);
                return Called;
            }
            catch (Exception exception)
            {
                error = exception.GetType().Name;
                return Failed;
            }
        }
    }
}

using System;
using System.Collections.Generic;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// L2-33 (CONCEALMENT.md sections 5.1 and 5.2): the Backup plugin's side of the
    /// concealment slot <c>heimdall.conceal.v1</c>, an AppDomain
    /// <c>IDictionary&lt;string, Delegate&gt;</c> the Conceal plugin publishes.
    ///
    /// Engine-free, and no compile dependency on the Conceal plugin: the slot is looked up
    /// again on every call, because plugin load order varies. With the slot absent
    /// (concealment off or not loaded), or without a usable "lease" entry, every call is a
    /// no-op: a lease comes back Skipped, nothing is concealed, nothing is revealed, and
    /// every caller behaves exactly as it did before concealment existed.
    ///
    /// The slot's own calls run on the game thread and never throw; a throw here anyway
    /// (a broken slot) is treated as a failed call, never passed on.
    /// </summary>
    internal sealed class ConcealLink
    {
        public const string SlotName = "heimdall.conceal.v1";
        /// <summary>The holder name every Backup lease is logged under.</summary>
        public const string Holder = "heimdall.backup";
        /// <summary>The refusal a caller reports when the slot is present but would not lease.</summary>
        public const string LeaseFailedReason = "conceal-lease-failed";
        /// <summary>The slot's limits for a lease's length.</summary>
        public const int MinSeconds = 1;
        public const int MaxSeconds = 600;

        /// <summary>The live AppDomain slot.</summary>
        public static readonly ConcealLink Current = new ConcealLink(delegate { return AppDomain.CurrentDomain.GetData(SlotName); });

        private readonly Func<object> _source;

        /// <summary>For tests: any source of the slot object (null = absent).</summary>
        public ConcealLink(Func<object> source)
        {
            _source = source;
        }

        /// <summary>One lease. Skipped: no slot, nothing was asked. Failed: the slot said no (token 0).</summary>
        internal struct Hold
        {
            public readonly long Token;
            public readonly bool Skipped;

            public Hold(long token, bool skipped)
            {
                Token = token;
                Skipped = skipped;
            }

            public bool Failed
            {
                get { return !Skipped && Token == 0; }
            }

            public bool Held
            {
                get { return !Skipped && Token != 0; }
            }
        }

        /// <summary>True when concealment is loaded and leasing is possible.</summary>
        public bool Present
        {
            get { return Get<Func<long, string, string, int, bool, long>>("lease") != null; }
        }

        /// <summary>
        /// Lease the group <paramref name="entityId"/> is in, so it never conceals while held;
        /// with <paramref name="reveal"/>, it is revealed before this returns.
        /// </summary>
        public Hold Lease(long entityId, string reason, int seconds, bool reveal)
        {
            var lease = Get<Func<long, string, string, int, bool, long>>("lease");
            if (lease == null) return new Hold(0, true);
            int clamped = Math.Max(MinSeconds, Math.Min(MaxSeconds, seconds));
            try
            {
                return new Hold(lease(entityId, Holder, reason ?? "backup", clamped, reveal), false);
            }
            catch (Exception)
            {
                return new Hold(0, false);
            }
        }

        /// <summary>Extend a held lease; false when it already ended (or nothing was held).</summary>
        public bool Renew(Hold hold, int seconds)
        {
            if (!hold.Held) return false;
            var renew = Get<Func<long, int, bool>>("renew");
            if (renew == null) return false;
            try
            {
                return renew(hold.Token, Math.Max(MinSeconds, Math.Min(MaxSeconds, seconds)));
            }
            catch (Exception)
            {
                return false;
            }
        }

        /// <summary>End a lease. A skipped or failed one needs nothing; one whose grids closed has ended already.</summary>
        public bool Release(Hold hold)
        {
            if (!hold.Held) return false;
            var release = Get<Func<long, bool>>("release");
            if (release == null) return false;
            try
            {
                return release(hold.Token);
            }
            catch (Exception)
            {
                return false;
            }
        }

        /// <summary>Release every lease in the list, then clear it.</summary>
        public int ReleaseAll(List<Hold> holds)
        {
            if (holds == null) return 0;
            int released = 0;
            foreach (Hold hold in holds) if (Release(hold)) released++;
            holds.Clear();
            return released;
        }

        /// <summary>False when the slot is absent.</summary>
        public bool IsConcealed(long entityId)
        {
            var call = Get<Func<long, bool>>("isConcealed");
            if (call == null) return false;
            try
            {
                return call(entityId);
            }
            catch (Exception)
            {
                return false;
            }
        }

        /// <summary>True when the slot is absent: a grid that was never concealed is settled.</summary>
        public bool IsSettled(long entityId)
        {
            var call = Get<Func<long, bool>>("isSettled");
            if (call == null) return true;
            try
            {
                return call(entityId);
            }
            catch (Exception)
            {
                return true;
            }
        }

        /// <summary>Reveal every concealed group within the radius of the point; 0 when the slot is absent.</summary>
        public int RevealNear(double x, double y, double z, double radius, string reason)
        {
            var call = Get<Func<double, double, double, double, string, int>>("revealNear");
            if (call == null) return 0;
            try
            {
                return call(x, y, z, radius, reason ?? "backup");
            }
            catch (Exception)
            {
                return 0;
            }
        }

        /// <summary>
        /// The grid's power as the Conceal plugin snapshotted it when the group concealed
        /// (the agreed slot entry "powerAtConceal", <c>Func&lt;long, bool?&gt;</c>). Null when
        /// the entry is absent or has no snapshot: the preview then holds the group as
        /// "power-unknown", never guesses.
        /// </summary>
        public bool? PowerAtConceal(long entityId)
        {
            var call = Get<Func<long, bool?>>("powerAtConceal");
            if (call == null) return null;
            try
            {
                return call(entityId);
            }
            catch (Exception)
            {
                return null;
            }
        }

        /// <summary>
        /// The power cleanup's observation reports: the live reading for a running grid; for
        /// a concealed one (its power distributor stopped updating), the snapshot taken at
        /// conceal time, or null (unknown) without one.
        /// </summary>
        public static bool? ObservedPower(bool concealed, bool? atConceal, bool? live)
        {
            return concealed ? atConceal : live;
        }

        /// <summary>The refusal for a lease, or null when the caller may go on.</summary>
        public static string Refusal(Hold hold)
        {
            return hold.Failed ? LeaseFailedReason : null;
        }

        private T Get<T>(string name) where T : class
        {
            IDictionary<string, Delegate> slot;
            try
            {
                slot = _source == null ? null : _source() as IDictionary<string, Delegate>;
            }
            catch (Exception)
            {
                return null;
            }

            if (slot == null) return null;
            Delegate value;
            try
            {
                if (!slot.TryGetValue(name, out value)) return null;
            }
            catch (Exception)
            {
                return null;
            }

            return value as T;
        }
    }
}

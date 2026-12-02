using System;
using System.Collections.Generic;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5-23: the Commands side of concealment's in-process slot
    /// <c>heimdall.conceal.v1</c> (CONCEALMENT.md 5.1, 5.2). BCL types only, so
    /// the offline tests drive it with fake delegates.
    /// <para>
    /// <see cref="Current"/> reads the slot again on every use, because plugin
    /// load order varies. A null result means concealment is off or not loaded,
    /// and the caller skips everything. A missing or mistyped key acts as "not
    /// concealed" or "not leased"; a call never throws out of here.
    /// </para>
    /// No player command reaches the slot except through these call sites, and
    /// none of them reveals except <see cref="RevealNear"/> before a teleport.
    /// </summary>
    public sealed class ConcealSlot
    {
        public const string SlotName = "heimdall.conceal.v1";
        public const string Holder = "commands";

        private readonly IDictionary<string, Delegate> _slot;

        private ConcealSlot(IDictionary<string, Delegate> slot)
        {
            _slot = slot;
        }

        public static ConcealSlot Current()
        {
            return From(AppDomain.CurrentDomain.GetData(SlotName) as IDictionary<string, Delegate>);
        }

        public static ConcealSlot From(IDictionary<string, Delegate> slot)
        {
            return slot == null ? null : new ConcealSlot(slot);
        }

        /// <summary>
        /// The lease length for !grids delete: the archive deadline plus a minute for
        /// the close, within the slot's 1-600 s range. The lease ends earlier, by
        /// release or when the grids close.
        /// </summary>
        public static int DeleteLeaseSeconds(int deadlineSeconds)
        {
            return Math.Max(1, Math.Min(600, deadlineSeconds + 60));
        }

        private T Get<T>(string key) where T : class
        {
            Delegate value;
            return _slot.TryGetValue(key, out value) ? value as T : null;
        }

        public bool IsConcealed(long entityId)
        {
            var call = Get<Func<long, bool>>("isConcealed");
            try
            {
                return call != null && call(entityId);
            }
            catch (Exception)
            {
                return false;
            }
        }

        /// <summary>A lease without reveal. 0: not leased (the caller refuses).</summary>
        public long Lease(long entityId, string reason, int seconds)
        {
            var call = Get<Func<long, string, string, int, bool, long>>("lease");
            try
            {
                return call == null ? 0 : call(entityId, Holder, reason, seconds, false);
            }
            catch (Exception)
            {
                return 0;
            }
        }

        public bool Release(long token)
        {
            var call = Get<Func<long, bool>>("release");
            if (token == 0 || call == null)
            {
                return false;
            }

            try
            {
                return call(token);
            }
            catch (Exception)
            {
                return false;
            }
        }

        /// <summary>The plugin's effective reveal distance; 0 while it is unknown (the plugin has not read the world yet).</summary>
        public double RevealDistance()
        {
            var call = Get<Func<double>>("revealDistance");
            double distance = 0;
            try
            {
                distance = call == null ? 0 : call();
            }
            catch (Exception)
            {
                distance = 0;
            }

            return distance > 0 && !double.IsInfinity(distance) && !double.IsNaN(distance) ? distance : 0;
        }

        /// <summary>
        /// Reveals every concealed group within the reveal distance of a destination. Returns the count, or 0.
        /// While the distance is still 0 nothing is called: nothing conceals in the first minutes after a start (L4).
        /// </summary>
        public int RevealNear(double x, double y, double z, string reason)
        {
            var call = Get<Func<double, double, double, double, string, int>>("revealNear");
            var distance = RevealDistance();
            try
            {
                return call == null || distance <= 0 ? 0 : call(x, y, z, distance, reason);
            }
            catch (Exception)
            {
                return 0;
            }
        }
    }
}

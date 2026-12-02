using System;
using System.Collections.Generic;

namespace Heimdall.Native.Panel
{
    /// <summary>
    /// L7-15: the panel's side of L4's concealment slot <c>heimdall.conceal.v1</c>
    /// (CONCEALMENT.md 5.1 and 5.2). Engine-free: BCL delegates only.
    ///
    /// <para>Find it each time it is needed: null means concealment is off or not
    /// loaded (plugin load order varies), and every call site then does what it did
    /// before. The slot runs on the game thread and never throws; a missing or
    /// throwing key still answers the safe value here.</para>
    ///
    /// <para>The rules: Fix ship leases with reveal and waits for isSettled before it
    /// reads seats, players or transfer state. Grid info, Inspect and My grids read
    /// isConcealed and never reveal. Ping never reveals. Goto reveals near the
    /// destination first.</para>
    /// </summary>
    public sealed class ConcealSlot
    {
        public const string Name = "heimdall.conceal.v1";
        /// <summary>The goto reveal radius until L4's revealDistance answers (L4, 1 Dec).</summary>
        public const double FallbackRevealDistance = 20000;
        public const string ConcealedText = GridProfile.ConcealedText;
        public const string Holder = "heimdall.panel";

        private readonly IDictionary<string, Delegate> _slot;

        public ConcealSlot(IDictionary<string, Delegate> slot)
        {
            _slot = slot;
        }

        public static ConcealSlot Find()
        {
            var slot = AppDomain.CurrentDomain.GetData(Name) as IDictionary<string, Delegate>;
            return slot == null ? null : new ConcealSlot(slot);
        }

        /// <summary>A token, or 0: not leased (unknown or closed entity, a failed reveal, a missing key).</summary>
        public long Lease(long entityId, string reason, int seconds, bool reveal)
        {
            var call = Get<Func<long, string, string, int, bool, long>>("lease");
            try
            {
                return call == null ? 0 : call(entityId, Holder, reason ?? string.Empty, seconds, reveal);
            }
            catch (Exception)
            {
                return 0;
            }
        }

        public bool Release(long token)
        {
            var call = Get<Func<long, bool>>("release");
            try
            {
                return token != 0 && call != null && call(token);
            }
            catch (Exception)
            {
                return false;
            }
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

        /// <summary>True when settled, or when the slot cannot say (L4's own fallback is true).</summary>
        public bool IsSettled(long entityId)
        {
            var call = Get<Func<long, bool>>("isSettled");
            try
            {
                return call == null || call(entityId);
            }
            catch (Exception)
            {
                return true;
            }
        }

        /// <summary>The number of groups revealed, or -1 when the slot has no revealNear.</summary>
        public int RevealNear(double x, double y, double z, double radius, string reason)
        {
            var call = Get<Func<double, double, double, double, string, int>>("revealNear");
            try
            {
                return call == null ? -1 : call(x, y, z, radius, reason ?? string.Empty);
            }
            catch (Exception)
            {
                return -1;
            }
        }

        /// <summary>L4's effective reveal distance (section 1.2), or the fallback while it is 0 or absent.</summary>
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

            return distance > 0 && !double.IsNaN(distance) && !double.IsInfinity(distance) ? distance : FallbackRevealDistance;
        }

        private T Get<T>(string key) where T : class
        {
            Delegate call;
            return _slot != null && _slot.TryGetValue(key, out call) ? call as T : null;
        }
    }
}

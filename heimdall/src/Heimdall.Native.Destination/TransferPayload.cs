using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;
using System.Web.Script.Serialization;

namespace Heimdall.Native.Destination
{
    /// <summary>
    /// The channel payload (slice E): a short header in front of the protobuf
    /// ship blueprint. The header carries the owner map the source resolved on
    /// its tick: every owner identity in the group to a world-independent key
    /// (<c>steam:&lt;id&gt;</c> for a player, <c>id:&lt;identity&gt;</c> otherwise),
    /// so the destination can remap owners into its own identities and the
    /// structure digest compares across worlds.
    ///
    /// Layout: "HEIMDALL-PAYLOAD/1\n", 4-byte big-endian header length, UTF-8
    /// JSON header, protobuf bytes. A payload without the magic is a bare
    /// protobuf blueprint (slice D) and has no owner map. The Controller treats
    /// the whole thing as opaque bytes; its digests cover all of it.
    /// </summary>
    public static class TransferPayload
    {
        public const string Magic = "HEIMDALL-PAYLOAD/1\n";
        public const string HeaderSchema = "heimdall.transfer-payload.v1";
        public const int MaxHeaderBytes = 256 * 1024;

        /// <summary>The header's <c>subject</c> for a character payload (F2); absent means a grid blueprint.</summary>
        public const string SubjectCharacter = "character";
        public const string SubjectGrid = "grid";

        public static byte[] Wrap(byte[] blueprint, IDictionary<long, string> owners)
        {
            return Wrap(blueprint, owners, null);
        }

        /// <summary>
        /// As <see cref="Wrap(byte[], IDictionary{long, string})"/>; a non-null
        /// <paramref name="subject"/> is written to the header (F2 writes
        /// <see cref="SubjectCharacter"/>, whose bytes are one protobuf
        /// <c>MyObjectBuilder_Character</c>).
        /// </summary>
        public static byte[] Wrap(byte[] blueprint, IDictionary<long, string> owners, string subject)
        {
            return Wrap(blueprint, owners, subject, null);
        }

        /// <summary>
        /// F3: <paramref name="passengers"/>, when non-null, is written as the
        /// header's <c>passengers</c> list (ship-with-players: who sits where,
        /// each with its inventory fingerprint).
        /// </summary>
        public static byte[] Wrap(byte[] blueprint, IDictionary<long, string> owners, string subject, object[] passengers)
        {
            var map = new Dictionary<string, object>();
            if (owners != null)
            {
                foreach (var pair in owners)
                {
                    map[pair.Key.ToString(CultureInfo.InvariantCulture)] = pair.Value;
                }
            }

            var fields = new Dictionary<string, object>
            {
                { "schema", HeaderSchema },
                { "owners", map }
            };
            if (subject != null)
            {
                fields["subject"] = subject;
            }

            if (passengers != null)
            {
                fields["passengers"] = passengers;
            }

            var header = new UTF8Encoding(false).GetBytes(new JavaScriptSerializer().Serialize(fields));
            var magic = Encoding.ASCII.GetBytes(Magic);
            var result = new byte[magic.Length + 4 + header.Length + blueprint.Length];
            Buffer.BlockCopy(magic, 0, result, 0, magic.Length);
            result[magic.Length] = (byte)(header.Length >> 24);
            result[magic.Length + 1] = (byte)(header.Length >> 16);
            result[magic.Length + 2] = (byte)(header.Length >> 8);
            result[magic.Length + 3] = (byte)header.Length;
            Buffer.BlockCopy(header, 0, result, magic.Length + 4, header.Length);
            Buffer.BlockCopy(blueprint, 0, result, magic.Length + 4 + header.Length, blueprint.Length);
            return result;
        }

        /// <summary>
        /// Split a payload. False only for a malformed header; a bare protobuf
        /// payload returns true with an empty owner map.
        /// </summary>
        public static bool TryUnwrap(byte[] payload, out byte[] blueprint, out Dictionary<long, string> owners)
        {
            string subject;
            return TryUnwrap(payload, out blueprint, out owners, out subject);
        }

        /// <summary>
        /// As the three-argument form, also giving the header's subject:
        /// <see cref="SubjectGrid"/> when absent (and for a bare payload),
        /// otherwise the exact value. An unknown subject is returned as is; the
        /// caller refuses it.
        /// </summary>
        public static bool TryUnwrap(byte[] payload, out byte[] blueprint, out Dictionary<long, string> owners, out string subject)
        {
            List<Dictionary<string, object>> passengers;
            return TryUnwrap(payload, out blueprint, out owners, out subject, out passengers);
        }

        /// <summary>
        /// As above, also giving the header's passenger list (empty when absent;
        /// entries that are not objects are dropped).
        /// </summary>
        public static bool TryUnwrap(byte[] payload, out byte[] blueprint, out Dictionary<long, string> owners, out string subject,
                                     out List<Dictionary<string, object>> passengers)
        {
            passengers = new List<Dictionary<string, object>>();
            subject = SubjectGrid;
            owners = new Dictionary<long, string>();
            blueprint = payload;
            var magic = Encoding.ASCII.GetBytes(Magic);
            if (payload == null || payload.Length < magic.Length + 4)
            {
                return payload != null;
            }

            for (var index = 0; index < magic.Length; index++)
            {
                if (payload[index] != magic[index])
                {
                    return true;
                }
            }

            var length = (payload[magic.Length] << 24) | (payload[magic.Length + 1] << 16) | (payload[magic.Length + 2] << 8) | payload[magic.Length + 3];
            if (length < 0 || length > MaxHeaderBytes || magic.Length + 4 + length > payload.Length)
            {
                blueprint = null;
                return false;
            }

            Dictionary<string, object> header;
            try
            {
                header = new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(
                    new UTF8Encoding(false, true).GetString(payload, magic.Length + 4, length));
            }
            catch (Exception)
            {
                blueprint = null;
                return false;
            }

            object value;
            if (header == null || !header.TryGetValue("schema", out value) || (value as string) != HeaderSchema)
            {
                blueprint = null;
                return false;
            }

            if (header.TryGetValue("subject", out value))
            {
                subject = value as string ?? string.Empty;
            }

            var list = header.TryGetValue("passengers", out value) ? value as System.Collections.IEnumerable : null;
            if (list != null && !(list is string))
            {
                foreach (var item in list)
                {
                    var entry = item as Dictionary<string, object>;
                    if (entry != null && passengers.Count < 64)
                    {
                        passengers.Add(entry);
                    }
                }
            }

            var map = header.TryGetValue("owners", out value) ? value as Dictionary<string, object> : null;
            if (map != null)
            {
                foreach (var pair in map)
                {
                    long identity;
                    var key = pair.Value as string;
                    if (long.TryParse(pair.Key, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out identity) && IsOwnerKey(key))
                    {
                        owners[identity] = key;
                    }
                }
            }

            blueprint = new byte[payload.Length - magic.Length - 4 - length];
            Buffer.BlockCopy(payload, magic.Length + 4 + length, blueprint, 0, blueprint.Length);
            return true;
        }

        /// <summary>The Steam ID of a <c>steam:</c> key, otherwise 0.</summary>
        public static ulong SteamOf(string key)
        {
            ulong steam;
            return key != null && key.StartsWith("steam:", StringComparison.Ordinal) &&
                   ulong.TryParse(key.Substring(6), NumberStyles.None, CultureInfo.InvariantCulture, out steam)
                ? steam
                : 0;
        }

        private static bool IsOwnerKey(string key)
        {
            return key == "nobody" || (key != null && key.Length < 40 &&
                                       (key.StartsWith("steam:", StringComparison.Ordinal) || key.StartsWith("id:", StringComparison.Ordinal)));
        }
    }
}

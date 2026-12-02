using System;
using System.Collections.Generic;
using System.IO;
using System.Text;
using System.Text.RegularExpressions;
using System.Web.Script.Serialization;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// On-disk vault layout, one folder per archive:
    ///
    ///   vault/&lt;archiveId&gt;/payload.sbcPB          the blueprint (MyObjectBuilder_Definitions/ShipBlueprints), protobuf
    ///   vault/&lt;archiveId&gt;/manifest.json          heimdall.backup.archive/1, written atomically, verified last
    ///   vault/&lt;archiveId&gt;/removal.json           written after the original was removed
    ///   vault/&lt;archiveId&gt;/restores/&lt;request&gt;.json  restore journal: started -> spawned -> verified
    ///
    /// The archive itself is never modified after it is verified. Every file is
    /// written through a temporary file and a move, like the C# FileGridStore.
    /// </summary>
    internal static class Vault
    {
        public const string ManifestSchema = "heimdall.backup.archive/1";
        public const string JournalSchema = "heimdall.backup.restore/1";

        private static readonly Regex SafeId = new Regex("^[a-z0-9][a-z0-9-]{0,63}\\z", RegexOptions.CultureInvariant);

        public static bool IsSafeId(string id)
        {
            return id != null && SafeId.IsMatch(id);
        }

        public static string ArchiveDir(string root, string archiveId)
        {
            if (!IsSafeId(archiveId)) throw new ArgumentException("archive id must match ^[a-z0-9][a-z0-9-]{0,63}$");
            return Path.Combine(root, "vault", archiveId);
        }

        public static string ManifestPath(string root, string archiveId)
        {
            return Path.Combine(ArchiveDir(root, archiveId), "manifest.json");
        }

        public static string PayloadPath(string root, string archiveId)
        {
            return Path.Combine(ArchiveDir(root, archiveId), "payload.sbcPB");
        }

        public static string JournalPath(string root, string archiveId, string requestId)
        {
            if (!IsSafeId(requestId)) throw new ArgumentException("request id must match ^[a-z0-9][a-z0-9-]{0,63}$");
            return Path.Combine(ArchiveDir(root, archiveId), "restores", requestId + ".json");
        }

        public static void WriteAtomic(string path, string text)
        {
            WriteAtomicBytes(path, new UTF8Encoding(false).GetBytes(text));
        }

        public static void WriteAtomicBytes(string path, byte[] bytes)
        {
            Directory.CreateDirectory(Path.GetDirectoryName(path));
            string temporary = path + ".tmp";
            using (var file = new FileStream(temporary, FileMode.Create, FileAccess.Write, FileShare.None))
            {
                file.Write(bytes, 0, bytes.Length);
                file.Flush(true);
            }

            if (File.Exists(path)) File.Replace(temporary, path, null);
            else File.Move(temporary, path);
        }

        public static Dictionary<string, object> ReadJson(string path)
        {
            if (!File.Exists(path)) return null;
            return new JavaScriptSerializer { MaxJsonLength = int.MaxValue }.DeserializeObject(File.ReadAllText(path)) as Dictionary<string, object>;
        }

        public static string Str(Dictionary<string, object> data, string key)
        {
            object value;
            return data != null && data.TryGetValue(key, out value) && value != null ? Convert.ToString(value, System.Globalization.CultureInfo.InvariantCulture) : null;
        }

        public static bool Bool(Dictionary<string, object> data, string key)
        {
            object value;
            return data != null && data.TryGetValue(key, out value) && value is bool && (bool)value;
        }

        public static List<Dictionary<string, object>> List(Dictionary<string, object> data, string key)
        {
            var list = new List<Dictionary<string, object>>();
            object value;
            if (data == null || !data.TryGetValue(key, out value) || value == null) return list;
            // Arrays and ArrayLists (parsed JSON) and List<T> (built in memory) alike.
            var items = value as System.Collections.IEnumerable;
            if (items == null || value is string) return list;
            foreach (object item in items)
            {
                var dict = item as Dictionary<string, object>;
                if (dict != null) list.Add(dict);
            }

            return list;
        }

        public static List<long> Longs(Dictionary<string, object> data, string key)
        {
            var list = new List<long>();
            object value;
            if (data == null || !data.TryGetValue(key, out value) || value == null) return list;
            var items = value as System.Collections.IEnumerable;
            if (items == null || value is string) return list;
            foreach (object item in items) list.Add(Convert.ToInt64(item, System.Globalization.CultureInfo.InvariantCulture));
            return list;
        }
    }
}

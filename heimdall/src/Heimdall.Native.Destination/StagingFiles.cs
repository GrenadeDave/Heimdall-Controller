using System;
using System.IO;
using System.Text;

namespace Heimdall.Native.Destination
{
    /// <summary>
    /// File rules for the destination's staging directory. There are no engine
    /// references, so the offline suite (verification/Test-DestinationStaging.ps1)
    /// compiles and runs this file exactly as shipped.
    ///
    /// - An envelope names its payload by a bare file name. The name resolves
    ///   only inside the staging directory, so a rooted path, a separator or a
    ///   ".." cannot escape it.
    /// - Reads are capped. A larger file is refused, never truncated.
    /// - Publishing replaces the target atomically (ReplaceFile/MoveFile). It
    ///   never deletes first, so a crash cannot leave the target missing.
    /// - An exclusive publish never overwrites an existing target.
    /// </summary>
    public static class StagingFiles
    {
        /// <summary>Matches the Rust store's per-payload cap.</summary>
        public const long MaxPayloadBytes = 4L * 1024 * 1024;

        /// <summary>An envelope is a small JSON header, not a payload.</summary>
        public const long MaxEnvelopeBytes = 64L * 1024;

        public const int MaxNameLength = 128;

        public const string ReasonNameMissing = "payload-name-missing";
        public const string ReasonNameInvalid = "payload-name-invalid";
        public const string ReasonOutsideStaging = "payload-outside-staging";
        public const string ReasonMissing = "payload-missing";
        public const string ReasonTooLarge = "payload-too-large";
        public const string ReasonEmpty = "payload-empty";
        public const string ReasonChanged = "payload-changed-while-reading";
        public const string ReasonUnreadable = "payload-unreadable";

        /// <summary>
        /// Resolve <paramref name="name"/> inside <paramref name="stagingDirectory"/>.
        /// Returns the full path, or null with <paramref name="reason"/> set.
        /// </summary>
        public static string ResolveInside(string stagingDirectory, string name, out string reason)
        {
            reason = null;
            if (string.IsNullOrEmpty(stagingDirectory))
            {
                reason = ReasonOutsideStaging;
                return null;
            }

            if (string.IsNullOrEmpty(name))
            {
                reason = ReasonNameMissing;
                return null;
            }

            if (name.Length > MaxNameLength || name == "." || name == ".." || !IsPlainName(name))
            {
                reason = ReasonNameInvalid;
                return null;
            }

            string root;
            string candidate;
            try
            {
                root = Path.GetFullPath(stagingDirectory).TrimEnd(
                    Path.DirectorySeparatorChar,
                    Path.AltDirectorySeparatorChar);
                candidate = Path.GetFullPath(Path.Combine(root, name));
            }
            catch (Exception)
            {
                reason = ReasonNameInvalid;
                return null;
            }

            // Defence in depth: whatever the name rules allow, the resolved
            // parent must be the staging directory itself.
            var parent = Path.GetDirectoryName(candidate);
            if (parent == null || !string.Equals(parent, root, StringComparison.OrdinalIgnoreCase))
            {
                reason = ReasonOutsideStaging;
                return null;
            }

            return candidate;
        }

        /// <summary>
        /// Read at most <paramref name="maxBytes"/>. The bytes returned are the
        /// bytes that must be hashed and deserialized; nothing re-reads the file.
        /// </summary>
        public static byte[] ReadCapped(string path, long maxBytes, out string reason)
        {
            reason = null;
            try
            {
                using (var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read))
                {
                    var length = stream.Length;
                    if (length > maxBytes)
                    {
                        reason = ReasonTooLarge;
                        return null;
                    }

                    if (length == 0)
                    {
                        reason = ReasonEmpty;
                        return null;
                    }

                    var buffer = new byte[length];
                    var offset = 0;
                    while (offset < buffer.Length)
                    {
                        var read = stream.Read(buffer, offset, buffer.Length - offset);
                        if (read <= 0)
                        {
                            reason = ReasonChanged;
                            return null;
                        }

                        offset += read;
                    }

                    // The file grew while it was read: refuse rather than
                    // accept a prefix of a payload still being written.
                    if (stream.ReadByte() != -1)
                    {
                        reason = ReasonChanged;
                        return null;
                    }

                    return buffer;
                }
            }
            catch (FileNotFoundException)
            {
                reason = ReasonMissing;
                return null;
            }
            catch (DirectoryNotFoundException)
            {
                reason = ReasonMissing;
                return null;
            }
            catch (Exception)
            {
                reason = ReasonUnreadable;
                return null;
            }
        }

        /// <summary>Write <paramref name="text"/> to a sibling temporary file and flush it to disk.</summary>
        public static string WriteTemporary(string target, string text)
        {
            var staging = target + ".tmp";
            var bytes = new UTF8Encoding(false).GetBytes(text);
            using (var stream = new FileStream(staging, FileMode.Create, FileAccess.Write, FileShare.None))
            {
                stream.Write(bytes, 0, bytes.Length);
                stream.Flush(true);
            }

            return staging;
        }

        /// <summary>
        /// Publish <paramref name="text"/> at <paramref name="target"/>, replacing an
        /// existing file atomically. Readers see the old or the new content, never
        /// a missing file.
        /// </summary>
        public static void PublishReplace(string target, string text)
        {
            PublishFile(WriteTemporary(target, text), target);
        }

        /// <summary>
        /// Publish an already written <paramref name="staging"/> file at
        /// <paramref name="target"/>, replacing an existing file atomically
        /// (ReplaceFile) instead of deleting it first.
        /// </summary>
        public static void PublishFile(string staging, string target)
        {
            if (File.Exists(target))
            {
                File.Replace(staging, target, null, true);
                return;
            }

            try
            {
                File.Move(staging, target);
            }
            catch (IOException)
            {
                // The target appeared between the check and the move.
                if (!File.Exists(target))
                {
                    throw;
                }

                File.Replace(staging, target, null, true);
            }
        }

        /// <summary>
        /// Publish <paramref name="text"/> at <paramref name="target"/> only if no file
        /// exists there. Returns false (and leaves the existing file untouched)
        /// when the target already exists.
        /// </summary>
        public static bool PublishExclusive(string target, string text)
        {
            if (File.Exists(target))
            {
                return false;
            }

            var staging = WriteTemporary(target, text);
            try
            {
                File.Move(staging, target);
                return true;
            }
            catch (IOException)
            {
                TryDelete(staging);
                if (File.Exists(target))
                {
                    return false;
                }

                throw;
            }
        }

        private static void TryDelete(string path)
        {
            try
            {
                File.Delete(path);
            }
            catch (IOException)
            {
            }
            catch (UnauthorizedAccessException)
            {
            }
        }

        private static bool IsPlainName(string name)
        {
            foreach (var c in name)
            {
                var allowed = (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
                              (c >= '0' && c <= '9') || c == '.' || c == '-' || c == '_';
                if (!allowed)
                {
                    return false;
                }
            }

            return true;
        }
    }
}

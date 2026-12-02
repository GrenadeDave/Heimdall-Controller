using System;
using System.IO;
using System.IO.Compression;
using System.Security.Cryptography;

namespace Heimdall.Native.Shared
{
    /// <summary>
    /// Versioned container for grid payloads (archives and transfer payloads).
    ///
    /// Layout, all integers little-endian, 52-byte header:
    ///
    ///   0..7    magic            89 48 50 43 0D 0A 1A 0A   ("\x89HPC\r\n\x1a\n")
    ///   8       header version   1
    ///   9       codec id         0 = none, 1 = deflate (RFC 1951, raw)
    ///   10..11  flags            0 (anything else is refused)
    ///   12..19  decoded length   bytes of the protobuf payload after decoding
    ///   20..51  decoded SHA-256  of those decoded bytes
    ///   52..    body             the encoded bytes
    ///
    /// Bytes that do not start with the magic are a legacy payload: raw, uncompressed
    /// protobuf exactly as every archive before codec v1 stored it, returned unchanged.
    /// The magic's first byte (0x89) followed by 'H' can never start the protobuf of a
    /// MyObjectBuilder_Definitions, and 0x0D 0x0A 0x1A 0x0A catches text-mode damage.
    ///
    /// The payload digest of an archive stays the SHA-256 of the stored bytes, so the
    /// Controller's integrity checks are unchanged. The decoded digest in the header
    /// proves that decoding gave back exactly what was encoded.
    /// </summary>
    public static class PayloadCodec
    {
        public const string Scheme = "heimdall.payload.codec/1";
        public const int HeaderVersion = 1;
        public const int HeaderLength = 52;

        /// <summary>Decoded payloads larger than this are refused (decompression-bomb guard).</summary>
        public const long DefaultMaxDecodedBytes = 512L * 1024 * 1024;

        public const byte CodecNone = 0;
        public const byte CodecDeflate = 1;

        private static readonly byte[] Magic = { 0x89, 0x48, 0x50, 0x43, 0x0D, 0x0A, 0x1A, 0x0A };

        public sealed class Decoded
        {
            /// <summary>The protobuf payload.</summary>
            public byte[] Bytes;

            /// <summary>"none", "deflate", or "legacy" for a payload without a header.</summary>
            public string Codec;

            public int HeaderVersion;
            public long StoredBytes;
            public string DecodedSha256;
        }

        public sealed class CodecException : Exception
        {
            public readonly string Code;

            public CodecException(string code, string detail)
                : base(code + ": " + detail)
            {
                Code = code;
            }
        }

        public static string CodecName(byte codec)
        {
            switch (codec)
            {
                case CodecNone: return "none";
                case CodecDeflate: return "deflate";
                default: return null;
            }
        }

        /// <summary>Parses "none", "deflate", "deflate-fastest" and "deflate-optimal".</summary>
        public static bool TryParse(string name, out byte codec, out CompressionLevel level)
        {
            level = CompressionLevel.Fastest;
            codec = CodecNone;
            switch (name)
            {
                case "none": return true;
                case "deflate":
                case "deflate-fastest": codec = CodecDeflate; return true;
                case "deflate-optimal": codec = CodecDeflate; level = CompressionLevel.Optimal; return true;
                default: return false;
            }
        }

        public static bool HasHeader(byte[] stored)
        {
            if (stored == null || stored.Length < Magic.Length) return false;
            for (int i = 0; i < Magic.Length; i++)
            {
                if (stored[i] != Magic[i]) return false;
            }

            return true;
        }

        public static byte[] Encode(byte[] payload, byte codec, CompressionLevel level)
        {
            if (payload == null) throw new ArgumentNullException("payload");
            if (CodecName(codec) == null) throw new CodecException("unsupported-codec", "codec id " + codec);

            byte[] body;
            if (codec == CodecNone)
            {
                body = payload;
            }
            else
            {
                using (var output = new MemoryStream(payload.Length / 3 + 64))
                {
                    using (var deflate = new DeflateStream(output, level, true))
                    {
                        deflate.Write(payload, 0, payload.Length);
                    }

                    body = output.ToArray();
                }
            }

            var stored = new byte[HeaderLength + body.Length];
            Buffer.BlockCopy(Magic, 0, stored, 0, Magic.Length);
            stored[8] = HeaderVersion;
            stored[9] = codec;
            WriteInt64(stored, 12, payload.Length);
            byte[] digest = Sha256(payload);
            Buffer.BlockCopy(digest, 0, stored, 20, digest.Length);
            Buffer.BlockCopy(body, 0, stored, HeaderLength, body.Length);
            return stored;
        }

        public static byte[] Encode(byte[] payload, string codecName)
        {
            byte codec;
            CompressionLevel level;
            if (!TryParse(codecName, out codec, out level)) throw new CodecException("unsupported-codec", codecName ?? "(null)");
            return Encode(payload, codec, level);
        }

        public static Decoded Decode(byte[] stored)
        {
            return Decode(stored, DefaultMaxDecodedBytes);
        }

        public static Decoded Decode(byte[] stored, long maxDecodedBytes)
        {
            if (stored == null) throw new ArgumentNullException("stored");
            if (!HasHeader(stored))
            {
                return new Decoded { Bytes = stored, Codec = "legacy", HeaderVersion = 0, StoredBytes = stored.Length, DecodedSha256 = null };
            }

            if (stored.Length < HeaderLength) throw new CodecException("truncated", "header needs " + HeaderLength + " bytes, have " + stored.Length);
            int version = stored[8];
            if (version != HeaderVersion) throw new CodecException("unsupported-version", "header version " + version);
            byte codec = stored[9];
            string name = CodecName(codec);
            if (name == null) throw new CodecException("unsupported-codec", "codec id " + codec);
            if (stored[10] != 0 || stored[11] != 0) throw new CodecException("unsupported-flags", "flags " + stored[10] + "," + stored[11]);
            long length = ReadInt64(stored, 12);
            if (length < 0 || length > maxDecodedBytes || length > int.MaxValue) throw new CodecException("too-large", "decoded length " + length);
            var expected = new byte[32];
            Buffer.BlockCopy(stored, 20, expected, 0, 32);

            byte[] payload;
            int bodyLength = stored.Length - HeaderLength;
            if (codec == CodecNone)
            {
                if (bodyLength != length) throw new CodecException("length-mismatch", "body " + bodyLength + " bytes, header says " + length);
                payload = new byte[bodyLength];
                Buffer.BlockCopy(stored, HeaderLength, payload, 0, bodyLength);
            }
            else
            {
                payload = new byte[length];
                try
                {
                    using (var input = new MemoryStream(stored, HeaderLength, bodyLength, false))
                    using (var deflate = new DeflateStream(input, CompressionMode.Decompress))
                    {
                        int read = 0;
                        while (read < payload.Length)
                        {
                            int n = deflate.Read(payload, read, payload.Length - read);
                            if (n <= 0) break;
                            read += n;
                        }

                        if (read != payload.Length) throw new CodecException("length-mismatch", "decoded " + read + " bytes, header says " + length);
                        if (deflate.Read(new byte[1], 0, 1) != 0) throw new CodecException("length-mismatch", "decoded more bytes than the header says");
                    }
                }
                catch (InvalidDataException error)
                {
                    throw new CodecException("corrupt", error.Message);
                }
            }

            byte[] actual = Sha256(payload);
            for (int i = 0; i < 32; i++)
            {
                if (actual[i] != expected[i]) throw new CodecException("digest-mismatch", "decoded bytes do not match the header digest");
            }

            return new Decoded { Bytes = payload, Codec = name, HeaderVersion = version, StoredBytes = stored.Length, DecodedSha256 = Hex(actual) };
        }

        private static byte[] Sha256(byte[] data)
        {
            using (SHA256 sha = SHA256.Create())
            {
                return sha.ComputeHash(data);
            }
        }

        private static string Hex(byte[] data)
        {
            var chars = new char[data.Length * 2];
            const string digits = "0123456789abcdef";
            for (int i = 0; i < data.Length; i++)
            {
                chars[i * 2] = digits[data[i] >> 4];
                chars[i * 2 + 1] = digits[data[i] & 15];
            }

            return new string(chars);
        }

        private static void WriteInt64(byte[] buffer, int offset, long value)
        {
            for (int i = 0; i < 8; i++) buffer[offset + i] = (byte)(value >> (8 * i));
        }

        private static long ReadInt64(byte[] buffer, int offset)
        {
            long value = 0;
            for (int i = 0; i < 8; i++) value |= (long)buffer[offset + i] << (8 * i);
            return value;
        }
    }
}

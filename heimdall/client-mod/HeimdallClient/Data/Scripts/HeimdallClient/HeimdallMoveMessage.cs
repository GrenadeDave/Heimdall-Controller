using System;
using System.Text;

namespace HeimdallClient
{
    /// <summary>
    /// The one message a Heimdall server sends the Heimdall client mod: "move to
    /// this server". Shared, byte for byte, by the mod (decoder) and the
    /// server plugin (encoder): the plugin compiles this same file.
    ///
    /// No game types and no reflection, so it runs inside the mod script
    /// whitelist and in offline tests. C# 6 at most (mod script compiler).
    ///
    /// Wire (version 1), little-endian, exactly 12 + n bytes:
    ///   0..3   'H' 'R' 'M' 'N'
    ///   4      version = 1
    ///   5      kind = 1 (move)
    ///   6..9   delay in milliseconds, uint32, at most 60000
    ///   10..11 address length n, uint16, 1..255
    ///   12..   address, ASCII "host:port" (letters, digits, '.', '-', ':',
    ///          '[' and ']'), port 1..65535
    /// Anything else is refused.
    /// </summary>
    public static class HeimdallMoveMessage
    {
        /// <summary>Secure message channel.</summary>
        public const ushort Channel = 18514;
        public const byte Version = 1;
        public const byte KindMove = 1;
        public const int MaxDelayMs = 60000;
        public const int MaxAddressLength = 255;
        private const int HeaderLength = 12;

        public static byte[] Encode(string address, int delayMs)
        {
            if (!ValidAddress(address))
            {
                throw new ArgumentException("address must be host:port", "address");
            }

            if (delayMs < 0 || delayMs > MaxDelayMs)
            {
                throw new ArgumentOutOfRangeException("delayMs");
            }

            var text = Encoding.ASCII.GetBytes(address);
            var bytes = new byte[HeaderLength + text.Length];
            bytes[0] = (byte)'H';
            bytes[1] = (byte)'R';
            bytes[2] = (byte)'M';
            bytes[3] = (byte)'N';
            bytes[4] = Version;
            bytes[5] = KindMove;
            bytes[6] = (byte)(delayMs & 0xFF);
            bytes[7] = (byte)((delayMs >> 8) & 0xFF);
            bytes[8] = (byte)((delayMs >> 16) & 0xFF);
            bytes[9] = (byte)((delayMs >> 24) & 0xFF);
            bytes[10] = (byte)(text.Length & 0xFF);
            bytes[11] = (byte)((text.Length >> 8) & 0xFF);
            Array.Copy(text, 0, bytes, HeaderLength, text.Length);
            return bytes;
        }

        public static bool TryDecode(byte[] data, out string address, out int delayMs)
        {
            address = null;
            delayMs = 0;
            if (data == null || data.Length < HeaderLength + 1 || data.Length > HeaderLength + MaxAddressLength)
            {
                return false;
            }

            if (data[0] != 'H' || data[1] != 'R' || data[2] != 'M' || data[3] != 'N'
                || data[4] != Version || data[5] != KindMove)
            {
                return false;
            }

            uint delay = (uint)data[6] | ((uint)data[7] << 8) | ((uint)data[8] << 16) | ((uint)data[9] << 24);
            int length = data[10] | (data[11] << 8);
            if (delay > MaxDelayMs || length != data.Length - HeaderLength)
            {
                return false;
            }

            for (var index = HeaderLength; index < data.Length; index++)
            {
                if (data[index] > 0x7F)
                {
                    return false;
                }
            }

            var text = Encoding.ASCII.GetString(data, HeaderLength, length);
            if (!ValidAddress(text))
            {
                return false;
            }

            address = text;
            delayMs = (int)delay;
            return true;
        }

        public static bool ValidAddress(string address)
        {
            if (string.IsNullOrEmpty(address) || address.Length > MaxAddressLength)
            {
                return false;
            }

            foreach (var character in address)
            {
                var ok = (character >= 'a' && character <= 'z') || (character >= 'A' && character <= 'Z')
                    || (character >= '0' && character <= '9')
                    || character == '.' || character == '-' || character == ':' || character == '[' || character == ']';
                if (!ok)
                {
                    return false;
                }
            }

            var colon = address.LastIndexOf(':');
            if (colon <= 0 || colon == address.Length - 1)
            {
                return false;
            }

            var host = address.Substring(0, colon);
            if (host.IndexOf(':') >= 0 && !(host.StartsWith("[") && host.EndsWith("]") && host.Length > 2))
            {
                return false;
            }

            int port;
            return int.TryParse(address.Substring(colon + 1), out port) && port >= 1 && port <= 65535
                && address.Substring(colon + 1).Length <= 5;
        }
    }
}

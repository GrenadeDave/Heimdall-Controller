// L1 wire check for the Heimdall client mod (heimdall/client-mod).
// This file is compiled together with the mod's own codec source
// (HeimdallMoveMessage.cs), which is the client half. The server half is the
// copy linked into Heimdall.Native.Redirect.dll, loaded by reflection. Both
// must produce and accept the same bytes, pinned here as golden hex.
//
// Build (framework csc, C# 5):
//   csc /langversion:5 /out:<dir>\client-mod-wire.exe verification\HeimdallClientModWireTests.cs
//       heimdall\client-mod\HeimdallClient\Data\Scripts\HeimdallClient\HeimdallMoveMessage.cs
// Run: client-mod-wire.exe <plugin bin dir>
using System;
using System.IO;
using System.Reflection;
using HeimdallClient;

public static class ClientModWireTests
{
    private static int _cases;
    private static int _failures;

    private static void Check(string name, bool ok, string detail)
    {
        _cases++;
        if (!ok) { _failures++; }
        Console.WriteLine((ok ? "pass " : "FAIL ") + name + " " + detail);
    }

    private static string Hex(byte[] b) { return b == null ? "null" : BitConverter.ToString(b).Replace("-", "").ToLowerInvariant(); }

    private static byte[] Bytes(string hex)
    {
        var bytes = new byte[hex.Length / 2];
        for (var i = 0; i < bytes.Length; i++) { bytes[i] = Convert.ToByte(hex.Substring(i * 2, 2), 16); }
        return bytes;
    }

    public static int Main(string[] args)
    {
        var plugin = Assembly.LoadFrom(Path.Combine(args[0], "Heimdall.Native.Redirect.dll"));
        var serverCodec = plugin.GetType("HeimdallClient.HeimdallMoveMessage", true);
        var serverEncode = serverCodec.GetMethod("Encode");
        var serverChannel = (ushort)serverCodec.GetField("Channel").GetValue(null);
        Check("channel-matches", serverChannel == HeimdallMoveMessage.Channel && serverChannel != 4352, serverChannel.ToString());

        // Golden: "HRMN" 01 01, delay LE, length LE, ASCII address.
        var golden = new[]
        {
            new object[] { "127.0.0.1:27124", 0, "48524d4e0101000000000f003132372e302e302e313a3237313234" },
            new object[] { "sector-beta.example.net:27016", 1500, "48524d4e0101dc0500001d00736563746f722d626574612e6578616d706c652e6e65743a3237303136" },
            new object[] { "[::1]:27124", 60000, "48524d4e010160ea00000b005b3a3a315d3a3237313234" },
        };
        foreach (var row in golden)
        {
            var address = (string)row[0];
            var delay = (int)row[1];
            var expected = (string)row[2];
            var client = HeimdallMoveMessage.Encode(address, delay);
            var server = (byte[])serverEncode.Invoke(null, new object[] { address, delay });
            Check("golden-client:" + address, Hex(client) == expected, Hex(client));
            Check("golden-server:" + address, Hex(server) == expected, Hex(server));
            string decoded;
            int decodedDelay;
            var ok = HeimdallMoveMessage.TryDecode(server, out decoded, out decodedDelay);
            Check("client-decodes-server:" + address, ok && decoded == address && decodedDelay == delay, decoded + "/" + decodedDelay);
        }

        var good = Bytes((string)golden[0][2]);
        var refused = new[]
        {
            new object[] { "null", null },
            new object[] { "empty", new byte[0] },
            new object[] { "header-only", Bytes("48524d4e0101000000000000") },
            new object[] { "bad-magic", Patch(good, 0, 0x54) },
            new object[] { "bad-version", Patch(good, 4, 2) },
            new object[] { "bad-kind", Patch(good, 5, 2) },
            new object[] { "delay-over-60s", Bytes("48524d4e010161ea00000b005b3a3a315d3a3237313234") },
            new object[] { "length-mismatch", Patch(good, 10, 0x0e) },
            new object[] { "trailing-byte", Append(good, 0x00) },
            new object[] { "non-ascii", Patch(good, 12, 0xC3) },
            new object[] { "space-in-address", Patch(good, 12, 0x20) },
            new object[] { "no-port", Frame("127.0.0.1") },
            new object[] { "port-zero", Frame("127.0.0.1:0") },
            new object[] { "port-too-big", Frame("127.0.0.1:65536") },
            new object[] { "port-long", Frame("127.0.0.1:000027124") },
            new object[] { "bare-ipv6", Frame("::1:27124") },
            new object[] { "steam-uri", Frame("steam://connect/1.2.3.4:27016") },
        };
        foreach (var row in refused)
        {
            string address;
            int delay;
            var ok = HeimdallMoveMessage.TryDecode((byte[])row[1], out address, out delay);
            Check("refuses:" + row[0], !ok && address == null, ok ? address : "refused");
        }

        var threw = false;
        try { serverEncode.Invoke(null, new object[] { "not an address", 0 }); }
        catch (TargetInvocationException error) { threw = error.InnerException is ArgumentException; }
        Check("server-refuses-bad-target", threw, threw ? "ArgumentException" : "no throw");

        Console.WriteLine("client-mod-wire-tests cases=" + _cases + " failures=" + _failures);
        return _failures == 0 ? 0 : 1;
    }

    private static byte[] Patch(byte[] source, int index, byte value)
    {
        var copy = (byte[])source.Clone();
        copy[index] = value;
        return copy;
    }

    private static byte[] Append(byte[] source, byte value)
    {
        var copy = new byte[source.Length + 1];
        Array.Copy(source, copy, source.Length);
        copy[source.Length] = value;
        return copy;
    }

    // A well-formed frame around an address the encoder itself would refuse.
    private static byte[] Frame(string address)
    {
        var text = System.Text.Encoding.ASCII.GetBytes(address);
        var bytes = new byte[12 + text.Length];
        var header = Bytes("48524d4e010100000000");
        Array.Copy(header, bytes, header.Length);
        bytes[10] = (byte)text.Length;
        Array.Copy(text, 0, bytes, 12, text.Length);
        return bytes;
    }
}

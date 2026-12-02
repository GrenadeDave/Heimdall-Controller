using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.IO.Compression;
using System.Text;
using System.Web.Script.Serialization;
using Heimdall.Native.Shared;

// Offline proof for Heimdall.Native.Shared PayloadCodec v1 and SpawnBudget (engine-free, C# 5).
// Usage: HeimdallSharedPerfTests.exe <summary.json> [payload files to benchmark...]
internal static class HeimdallSharedPerfTests
{
    private static readonly List<object> Checks = new List<object>();
    private static int _failed;

    private static int Main(string[] args)
    {
        if (args.Length < 1) { Console.Error.WriteLine("usage: <summary.json> [payload...]"); return 2; }
        Run("legacy-passthrough", LegacyPassthrough);
        Run("round-trip-none", delegate { return RoundTrip("none"); });
        Run("round-trip-deflate-fastest", delegate { return RoundTrip("deflate-fastest"); });
        Run("round-trip-deflate-optimal", delegate { return RoundTrip("deflate-optimal"); });
        Run("round-trip-empty", EmptyPayload);
        Run("golden-header", GoldenHeader);
        Run("refuses-truncated-header", delegate { return Refuses(Cut(Sample("deflate"), 30), "truncated"); });
        Run("refuses-future-version", delegate { byte[] b = Sample("deflate"); b[8] = 2; return Refuses(b, "unsupported-version"); });
        Run("refuses-unknown-codec", delegate { byte[] b = Sample("deflate"); b[9] = 7; return Refuses(b, "unsupported-codec"); });
        Run("refuses-flags", delegate { byte[] b = Sample("none"); b[10] = 1; return Refuses(b, "unsupported-flags"); });
        Run("refuses-short-body", delegate { return Refuses(Cut(Sample("deflate"), Sample("deflate").Length - 5), "corrupt", "length-mismatch"); });
        Run("refuses-none-length-mismatch", delegate { return Refuses(Cut(Sample("none"), Sample("none").Length - 1), "length-mismatch"); });
        Run("refuses-wrong-length-field", delegate { byte[] b = Sample("deflate"); b[12] ^= 1; return Refuses(b, "length-mismatch", "digest-mismatch"); });
        Run("refuses-digest-mismatch", delegate { byte[] b = Sample("none"); b[PayloadCodec.HeaderLength + 3] ^= 0xFF; return Refuses(b, "digest-mismatch"); });
        Run("refuses-oversize", delegate
        {
            try { PayloadCodec.Decode(Sample("deflate"), 10); return "decoded"; }
            catch (PayloadCodec.CodecException e) { return e.Code == "too-large" ? null : e.Code; }
        });
        Run("refuses-unknown-name", delegate
        {
            try { PayloadCodec.Encode(new byte[1], "zstd"); return "encoded"; }
            catch (PayloadCodec.CodecException e) { return e.Code == "unsupported-codec" ? null : e.Code; }
        });

        Run("budget-small-units-fill-one-frame", BudgetSmallUnits);
        Run("budget-oversized-unit-needs-a-full-bucket", BudgetOversized);
        Run("budget-debt-is-repaid-before-more-work", BudgetDebt);
        Run("budget-starvation-guard", BudgetStarvation);
        Run("budget-shared-slot-is-one-ledger", BudgetShared);
        Run("budget-long-run-average", BudgetAverage);

        var bench = new List<object>();
        for (int i = 1; i < args.Length; i++) bench.Add(Bench(args[i]));

        var summary = new Dictionary<string, object>
        {
            { "schema", "heimdall.shared-perf-tests/1" },
            { "codecScheme", PayloadCodec.Scheme },
            { "checks", Checks },
            { "failed", _failed },
            { "bench", bench },
        };
        File.WriteAllText(args[0], new JavaScriptSerializer().Serialize(summary), new UTF8Encoding(false));
        Console.WriteLine("shared-perf-tests checks=" + Checks.Count + " failed=" + _failed);
        return _failed == 0 ? 0 : 1;
    }

    private static void Run(string name, Func<string> check)
    {
        string problem;
        try { problem = check(); }
        catch (Exception error) { problem = error.GetType().Name + ": " + error.Message; }
        if (problem != null) _failed++;
        Checks.Add(new Dictionary<string, object> { { "name", name }, { "ok", problem == null }, { "detail", problem } });
        Console.WriteLine((problem == null ? "ok   " : "FAIL ") + name + (problem == null ? "" : " " + problem));
    }

    private static byte[] Payload()
    {
        // Protobuf-like, compressible, deterministic.
        var text = new StringBuilder();
        for (int i = 0; i < 4000; i++) text.Append("MyObjectBuilder_CubeBlock LargeBlockArmorBlock ").Append(i % 97).Append(';');
        byte[] bytes = Encoding.UTF8.GetBytes(text.ToString());
        bytes[0] = 0x0A; // a protobuf field-1 tag, as a real payload starts
        return bytes;
    }

    private static byte[] Sample(string codec)
    {
        return PayloadCodec.Encode(Payload(), codec);
    }

    private static byte[] Cut(byte[] bytes, int length)
    {
        var cut = new byte[length];
        Buffer.BlockCopy(bytes, 0, cut, 0, length);
        return cut;
    }

    private static bool Same(byte[] a, byte[] b)
    {
        if (a.Length != b.Length) return false;
        for (int i = 0; i < a.Length; i++) if (a[i] != b[i]) return false;
        return true;
    }

    private static string LegacyPassthrough()
    {
        byte[] raw = Payload();
        PayloadCodec.Decoded decoded = PayloadCodec.Decode(raw);
        if (decoded.Codec != "legacy") return "codec " + decoded.Codec;
        if (!ReferenceEquals(decoded.Bytes, raw) && !Same(decoded.Bytes, raw)) return "bytes changed";
        if (PayloadCodec.HasHeader(raw)) return "legacy payload reported a header";
        return null;
    }

    private static string RoundTrip(string codec)
    {
        byte[] raw = Payload();
        byte[] stored = PayloadCodec.Encode(raw, codec);
        if (!PayloadCodec.HasHeader(stored)) return "no header";
        PayloadCodec.Decoded decoded = PayloadCodec.Decode(stored);
        if (!Same(decoded.Bytes, raw)) return "bytes differ";
        string expected = codec == "none" ? "none" : "deflate";
        if (decoded.Codec != expected) return "codec " + decoded.Codec;
        if (codec != "none" && stored.Length >= raw.Length) return "deflate did not shrink a compressible payload";
        return null;
    }

    private static string EmptyPayload()
    {
        foreach (string codec in new[] { "none", "deflate" })
        {
            PayloadCodec.Decoded decoded = PayloadCodec.Decode(PayloadCodec.Encode(new byte[0], codec));
            if (decoded.Bytes.Length != 0) return codec + " empty payload decoded to " + decoded.Bytes.Length + " bytes";
        }

        return null;
    }

    private static string GoldenHeader()
    {
        // Pinned bytes: changing the layout must change this test.
        byte[] stored = PayloadCodec.Encode(Encoding.ASCII.GetBytes("abc"), "none");
        string hex = BitConverter.ToString(stored).Replace("-", "").ToLowerInvariant();
        const string expected =
            "894850430d0a1a0a" + "01" + "00" + "0000" + "0300000000000000" +
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad" + "616263";
        return hex == expected ? null : "got " + hex;
    }

    private static string Refuses(byte[] stored, params string[] codes)
    {
        try
        {
            PayloadCodec.Decode(stored);
            return "decoded";
        }
        catch (PayloadCodec.CodecException error)
        {
            return Array.IndexOf(codes, error.Code) >= 0 ? null : "code " + error.Code;
        }
    }

    private static object Bench(string path)
    {
        byte[] stored = File.ReadAllBytes(path);
        byte[] raw = PayloadCodec.Decode(stored).Bytes;
        var rows = new List<object>();
        foreach (string codec in new[] { "none", "deflate-fastest", "deflate-optimal" })
        {
            byte[] encoded = null;
            double encodeMs = Best(delegate { encoded = PayloadCodec.Encode(raw, codec); });
            double decodeMs = Best(delegate { PayloadCodec.Decode(encoded); });
            rows.Add(new Dictionary<string, object>
            {
                { "codec", codec }, { "storedBytes", encoded.Length },
                { "ratio", Math.Round((double)encoded.Length / raw.Length, 4) },
                { "encodeMs", Math.Round(encodeMs, 2) }, { "decodeMs", Math.Round(decodeMs, 2) },
            });
        }

        return new Dictionary<string, object> { { "file", path }, { "decodedBytes", raw.Length }, { "rows", rows } };
    }

    private static double Best(Action action)
    {
        double best = double.MaxValue;
        for (int i = 0; i < 7; i++)
        {
            var watch = Stopwatch.StartNew();
            action();
            best = Math.Min(best, watch.Elapsed.TotalMilliseconds);
        }

        return best;
    }

    // ---------------------------------------------------------------- SpawnBudget

    private static string BudgetSmallUnits()
    {
        SpawnBudget b = SpawnBudget.Private(8, 600);
        int ran = 0;
        for (int i = 0; i < 10; i++)
        {
            SpawnBudget.Admission a = b.TryAdmit(100, 3, 0);
            if (!a.Admitted) break;
            b.Charge(100, 3);
            ran++;
        }

        // 8 ms of tokens: 3 + 3 run (2 left < 3), the third waits.
        if (ran != 2) return "ran " + ran;
        if (!b.TryAdmit(101, 3, 1).Admitted) return "next frame refused";
        return null;
    }

    private static string BudgetOversized()
    {
        SpawnBudget b = SpawnBudget.Private(8, 600);
        b.Charge(200, 1); // other spawn work this frame
        if (b.TryAdmit(200, 700, 0).Admitted) return "oversized ran on a frame with other work";
        SpawnBudget.Admission a = b.TryAdmit(201, 700, 1);
        if (!a.Admitted || a.Reason != "oversized-full-bucket") return "oversized refused on a full bucket: " + a.Reason;
        return null;
    }

    private static string BudgetDebt()
    {
        SpawnBudget b = SpawnBudget.Private(8, 600);
        if (!b.TryAdmit(300, 40, 0).Admitted) return "first unit refused";
        b.Charge(300, 40); // tokens 8 - 40 = -32: four frames of debt
        for (long f = 301; f <= 304; f++)
        {
            if (b.TryAdmit(f, 1, 0).Admitted) return "admitted during debt at frame " + f + " tokens " + b.Tokens(f);
        }

        if (!b.TryAdmit(305, 1, 0).Admitted) return "still refused after the debt was repaid, tokens " + b.Tokens(305);
        return null;
    }

    private static string BudgetStarvation()
    {
        SpawnBudget b = SpawnBudget.Private(8, 5);
        b.Charge(400, 10000);
        SpawnBudget.Admission a = b.TryAdmit(401, 1, 5);
        if (!a.Admitted || a.Reason != "starvation-guard") return "guard did not admit: " + a.Reason;
        if (b.UnitsForced != 1) return "forced " + b.UnitsForced;
        return null;
    }

    private static string BudgetShared()
    {
        AppDomain.CurrentDomain.SetData(SpawnBudget.SlotKey, null);
        SpawnBudget first = SpawnBudget.Shared(8, 600);
        SpawnBudget second = SpawnBudget.Shared(50, 600); // a second plugin: same ledger, first budget wins
        if (second.BudgetMsPerFrame != 8) return "second caller changed the budget to " + second.BudgetMsPerFrame;
        first.TryAdmit(500, 6, 0);
        first.Charge(500, 6);
        if (second.TryAdmit(500, 6, 0).Admitted) return "second spawner did not see the first one's spend";
        if (!(AppDomain.CurrentDomain.GetData(SpawnBudget.SlotKey) is double[])) return "slot does not hold a BCL double[]";
        AppDomain.CurrentDomain.SetData(SpawnBudget.SlotKey, null);
        return null;
    }

    private static string BudgetAverage()
    {
        // Two spawners pushing random units for 2,000 frames never average above the budget.
        SpawnBudget b = SpawnBudget.Private(8, 100000);
        var random = new Random(7);
        double spent = 0;
        int waitA = 0, waitB = 0;
        const int frames = 2000;
        for (long f = 1; f <= frames; f++)
        {
            double a = random.NextDouble() < 0.1 ? 60 : 2 + random.NextDouble() * 4;
            double c = 1 + random.NextDouble() * 3;
            if (b.TryAdmit(f, a, waitA).Admitted) { b.Charge(f, a); spent += a; waitA = 0; } else waitA++;
            if (b.TryAdmit(f, c, waitB).Admitted) { b.Charge(f, c); spent += c; waitB = 0; } else waitB++;
        }

        double average = spent / frames;
        if (average > 8.0 + 60.0 / frames) return "average " + average;
        if (average < 6.0) return "budget under-used: average " + average;
        return null;
    }
}

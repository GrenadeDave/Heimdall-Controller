// L7-07 layout harness: stand-ins for the few ModAPI calls the panel screen
// makes (build 26815074), so the real HeimdallPanelScreen.cs can be compiled
// and drawn offline. They record what would be drawn; nothing here ships.
// VRageMath (Color, Vector2, Vector4) is the real VRage.Math.dll.
using System;
using System.Collections.Generic;
using VRageMath;

namespace VRage.Utils
{
    public struct MyStringId
    {
        public string Text;

        public static MyStringId GetOrCompute(string text)
        {
            return new MyStringId { Text = text };
        }
    }

    public enum MyGuiDrawAlignEnum
    {
        HORISONTAL_LEFT_AND_VERTICAL_TOP,
        HORISONTAL_CENTER_AND_VERTICAL_TOP,
        HORISONTAL_RIGHT_AND_VERTICAL_TOP,
        HORISONTAL_LEFT_AND_VERTICAL_CENTER,
        HORISONTAL_CENTER_AND_VERTICAL_CENTER
    }
}

namespace VRage.Input
{
    public enum MyKeys
    {
        None, Escape, Enter, Tab, Up, Down, PageUp, PageDown, Home, End, Left, Right, F5, Back, Space, W, A, S, D
    }
}

namespace VRage.ModAPI
{
    using System.Collections.Generic;
    using VRage.Input;

    /// <summary>L7-13: the members of the ModAPI input the staff form uses (typed text and a held Backspace).</summary>
    public interface IMyInput
    {
        List<char> TextInput { get; }
        bool IsKeyPress(MyKeys key);
        bool IsNewKeyPressed(MyKeys key);
        bool IsAnyShiftKeyPressed();
        bool IsNewLeftMousePressed();
    }
}

namespace Sandbox.ModAPI
{
    using VRage.Input;
    using VRage.Utils;

    public enum MyScreenSpaceLayer
    {
        AboveHud
    }

    public sealed class DrawnText
    {
        public string Text;
        public float X;
        public float Y;
        public float Scale;
        public bool Centered;
        public float MaxWidth;
        public int Order;
        public Color Color;
    }

    public sealed class DrawnRect
    {
        public string Material;
        public float X;
        public float Y;
        public float W;
        public float H;
        public Color Color;
        public int Order;
    }

    /// <summary>What one frame drew, in order.</summary>
    public static class Recorder
    {
        public static readonly List<DrawnText> Texts = new List<DrawnText>();
        public static readonly List<DrawnRect> Rects = new List<DrawnRect>();
        public static int Order;
        public static readonly HashSet<string> Materials = new HashSet<string> { "Square", "WhiteDot" };

        public static void Clear()
        {
            Texts.Clear();
            Rects.Clear();
            Order = 0;
        }
    }

    public static class MyScreenSpaceSprite
    {
        public static void Draw(MyStringId material, Vector2 position, Vector2 size, Color color, MyGuiDrawAlignEnum align, float rotation, MyScreenSpaceLayer layer)
        {
            Recorder.Rects.Add(new DrawnRect { Material = material.Text, X = position.X, Y = position.Y, W = size.X, H = size.Y, Color = color, Order = Recorder.Order++ });
        }

        public static bool IsMaterialAvailable(MyStringId material)
        {
            return Recorder.Materials.Contains(material.Text);
        }
    }

    public static class MyScreenSpaceText
    {
        public static void Draw(string font, string text, Vector2 position, float scale, Color color, MyGuiDrawAlignEnum align, float maxWidth, MyScreenSpaceLayer layer)
        {
            Recorder.Texts.Add(new DrawnText
            {
                Text = text, X = position.X, Y = position.Y, Scale = scale, MaxWidth = maxWidth, Order = Recorder.Order++, Color = color,
                Centered = align == MyGuiDrawAlignEnum.HORISONTAL_CENTER_AND_VERTICAL_TOP
            });
        }

        public static bool IsFontAvailable(string font)
        {
            return font == "White";
        }
    }

    public static class MyScreenSpace
    {
        public static Vector2? Cursor;

        /// <summary>The safe GUI box is 4:3 (height x 4/3), as MyGuiManager.UpdateScreenSize makes it; 1080 p here.</summary>
        public static Vector2 NormalizedSizeToPixels(Vector2 size)
        {
            return new Vector2(size.X * 1441f, size.Y * 1080f);
        }

        public static bool TryGetCursorPosition(out Vector2 position)
        {
            position = Cursor ?? Vector2.Zero;
            return Cursor.HasValue;
        }
    }

    public sealed class StubInput : VRage.ModAPI.IMyInput
    {
        public readonly HashSet<MyKeys> NewKeys = new HashSet<MyKeys>();
        /// <summary>L7-13: this frame's typed characters, and keys held down.</summary>
        public readonly List<char> Typed = new List<char>();
        public readonly HashSet<MyKeys> Held = new HashSet<MyKeys>();

        public List<char> TextInput
        {
            get { return Typed; }
        }

        public bool IsKeyPress(MyKeys key)
        {
            return Held.Contains(key);
        }
        public bool Shift;
        public bool Click;
        public int Wheel;

        public int DeltaMouseScrollWheelValue()
        {
            return Wheel;
        }

        public bool IsNewLeftMousePressed()
        {
            return Click;
        }

        public bool IsNewKeyPressed(MyKeys key)
        {
            return NewKeys.Contains(key);
        }

        public bool IsAnyShiftKeyPressed()
        {
            return Shift;
        }

        public bool IsAnyCtrlKeyPressed()
        {
            return false;
        }
    }

    public static class MyAPIGateway
    {
        public static StubInput Input = new StubInput();
    }

    public abstract class MyModScreen
    {
        protected MyModScreen(string name, Vector2? position, Vector2? size, Vector4? background, string texture, bool isTopMostScreen)
        {
        }

        public bool CloseOnEscape { get; set; }
        public bool CloseButtonEnabled { get; set; }
        public bool DrawMouseCursor { get; set; }
        public bool EnabledBackgroundFade { get; set; }
        public bool Closed { get; private set; }

        public void Close()
        {
            Closed = true;
        }

        protected virtual void OnOpened()
        {
        }

        protected virtual void OnHandleInput()
        {
        }

        protected virtual void OnDraw(float transitionAlpha)
        {
        }

        protected virtual bool OnCancelling()
        {
            return true;
        }

        public void HarnessOpen()
        {
            OnOpened();
        }

        public void HarnessDraw()
        {
            Recorder.Clear();
            OnDraw(1f);
        }

        public void HarnessInput()
        {
            OnHandleInput();
        }

        /// <summary>Esc: the game asks OnCancelling, and closes only on true (MyGuiScreenModHost.Canceling).</summary>
        public void HarnessEscape()
        {
            if (CloseOnEscape && OnCancelling())
            {
                Closed = true;
            }
        }
    }
}

namespace HeimdallClient
{
    /// <summary>The panel session, preview only: every request is answered from HeimdallPanelPreview.</summary>
    public sealed class HeimdallPanelSession
    {
        public readonly Queue<KeyValuePair<string, string[]>> Sent = new Queue<KeyValuePair<string, string[]>>();
        public readonly List<string> SentOps = new List<string>();

        public bool Preview
        {
            get { return true; }
        }

        public bool Send(string op, string[] args)
        {
            Sent.Enqueue(new KeyValuePair<string, string[]>(op, args ?? new string[0]));
            SentOps.Add(op);
            return true;
        }

        public bool Waiting(string op)
        {
            foreach (var item in Sent)
            {
                if (item.Key == op)
                {
                    return true;
                }
            }

            return false;
        }
    }
}

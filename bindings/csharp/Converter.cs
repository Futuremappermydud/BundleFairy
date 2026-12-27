using System;
using System.Runtime.InteropServices;
using System.Text;

namespace BundleFairy
{
    public enum Status
    {
        Ok = 0,
        InvalidArgument = 1,
        Malformed = 2,
        Unsupported = 3,
        LimitExceeded = 4,
        Internal = 5,
    }

    public sealed class BundleFairyException : Exception
    {
        public Status Status { get; }

        internal BundleFairyException(Status status, string message) : base(message) => Status = status;
    }

    public sealed class Conversion
    {
        public byte[] Data { get; }
        public string ReportJson { get; }

        internal Conversion(byte[] data, string reportJson)
        {
            Data = data;
            ReportJson = reportJson;
        }
    }

    public sealed class AvatarInfo
    {
        /// <summary>Empty if the avatar has no cover.</summary>
        public byte[] CoverPng { get; }
        public string DescriptionJson { get; }

        internal AvatarInfo(byte[] coverPng, string descriptionJson)
        {
            CoverPng = coverPng;
            DescriptionJson = descriptionJson;
        }
    }

    /// <summary>Calls block; run them off Unity's main thread.</summary>
    public static class Converter
    {
        private const uint AbiVersion = 1;

        /// <summary>Include this in cache keys: output may change with it.</summary>
        public static uint TranslatorRevision
        {
            get
            {
                CheckAbi();
                return Native.bf_translator_revision();
            }
        }

        /// <summary>Describes an asset as JSON.</summary>
        public static string Inspect(byte[] input)
        {
            if (input == null) throw new ArgumentNullException(nameof(input));
            CheckAbi();
            return Finish(Native.bf_inspect(input, Length(input))).ReportJson;
        }

        /// <param name="target">A profile id such as <c>pc-birp-spi</c>.</param>
        public static Conversion Convert(byte[] input, string target)
        {
            if (input == null) throw new ArgumentNullException(nameof(input));
            if (target == null) throw new ArgumentNullException(nameof(target));
            CheckAbi();
            return Finish(Native.bf_convert(input, Length(input), Encoding.UTF8.GetBytes(target + "\0")));
        }

        /// <summary>Describes a PC Custom Avatars .avatar file.</summary>
        public static AvatarInfo DescribeAvatar(byte[] input)
        {
            if (input == null) throw new ArgumentNullException(nameof(input));
            CheckAbi();
            var found = Finish(Native.bf_describe_avatar(input, Length(input)));
            return new AvatarInfo(found.Data, found.ReportJson);
        }

        /// <summary>A name for converted output, which changes whenever the output may.</summary>
        public static string CacheKey(byte[] input, string target)
        {
            if (input == null) throw new ArgumentNullException(nameof(input));
            if (target == null) throw new ArgumentNullException(nameof(target));
            CheckAbi();
            var terminated = Encoding.UTF8.GetBytes(target + "\0");
            return Finish(Native.bf_cache_key(input, Length(input), terminated)).ReportJson;
        }

        private static UIntPtr Length(byte[] input) => new UIntPtr((uint)input.Length);

        private static void CheckAbi()
        {
            var actual = Native.bf_abi_version();
            if (actual != AbiVersion)
                throw new InvalidOperationException($"bundle_fairy ABI is {actual}, expected {AbiVersion}");
        }

        private static Conversion Finish(IntPtr result)
        {
            try
            {
                var status = (Status)Native.bf_result_status(result);
                var text = Encoding.UTF8.GetString(Copy(Native.bf_result_text(result, out var textLength), textLength));
                if (status != Status.Ok) throw new BundleFairyException(status, text);
                return new Conversion(Copy(Native.bf_result_data(result, out var dataLength), dataLength), text);
            }
            finally
            {
                Native.bf_result_free(result);
            }
        }

        private static byte[] Copy(IntPtr source, UIntPtr length)
        {
            var bytes = new byte[checked((int)length.ToUInt64())];
            if (bytes.Length > 0) Marshal.Copy(source, bytes, 0, bytes.Length);
            return bytes;
        }
    }

    internal static class Native
    {
        private const string Library = "bundle_fairy";
        private const CallingConvention C = CallingConvention.Cdecl;

        [DllImport(Library, CallingConvention = C)]
        internal static extern uint bf_abi_version();

        [DllImport(Library, CallingConvention = C)]
        internal static extern uint bf_translator_revision();

        [DllImport(Library, CallingConvention = C)]
        internal static extern IntPtr bf_inspect(byte[] input, UIntPtr length);

        [DllImport(Library, CallingConvention = C)]
        internal static extern IntPtr bf_convert(byte[] input, UIntPtr length, byte[] target);

        [DllImport(Library, CallingConvention = C)]
        internal static extern IntPtr bf_describe_avatar(byte[] input, UIntPtr length);

        [DllImport(Library, CallingConvention = C)]
        internal static extern IntPtr bf_cache_key(byte[] input, UIntPtr length, byte[] target);

        [DllImport(Library, CallingConvention = C)]
        internal static extern int bf_result_status(IntPtr result);

        [DllImport(Library, CallingConvention = C)]
        internal static extern IntPtr bf_result_data(IntPtr result, out UIntPtr length);

        [DllImport(Library, CallingConvention = C)]
        internal static extern IntPtr bf_result_text(IntPtr result, out UIntPtr length);

        [DllImport(Library, CallingConvention = C)]
        internal static extern void bf_result_free(IntPtr result);
    }
}

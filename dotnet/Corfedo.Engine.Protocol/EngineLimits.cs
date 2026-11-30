namespace Corfedo.Engine.Protocol.V1
{
    /// <summary>
    /// Protocol bounds that the engine enforces and the platform plans within. The engine's protocol tests check every value
    /// against its Rust constant.
    /// </summary>
    public static class EngineLimits
    {
        /// <summary>Encoded bytes of one unary message or stream message, at most.</summary>
        public const int MaxMessageBytes = 4 * 1024 * 1024;
        /// <summary>Shard placements a search node may register, at most.</summary>
        public const int MaxNodeAssignments = 16_384;
        /// <summary>Framed bytes of one assignment entry at the widest assignment revision, at most.</summary>
        public const int MaxEntryBytes = 1_000;
        /// <summary>Encoded bytes of one assignment part or readiness part, at most.</summary>
        public const int PartBytes = 1024 * 1024;
        /// <summary>Parts of one assignment set, at most; any set within <see cref="MaxNodeAssignments"/> fits.</summary>
        public const int MaxParts = 16;
        /// <summary>
        /// Memory a tenant's module index retains besides the module shares of its builds: the base slack each index in service
        /// keeps.
        /// </summary>
        public const int ModuleIndexBaseBytes = 1024 * 1024;
        /// <summary>
        /// Transient memory of a shard load besides the shard's declared resident bytes: 8 bytes per file for 100,000 files,
        /// a 4 KiB language key list and 64 KiB of fixed state.
        /// </summary>
        public const int ShardLoadBytes = 869_632;
        /// <summary>
        /// Transient memory of a module index rebuild besides <see cref="ModuleIndexBaseBytes"/> and its largest build: a
        /// rebuild's envelope is this plus the base, the largest build's module records payload and
        /// <see cref="ModuleIndexDecodedPerShareByte"/> times its module share.
        /// </summary>
        public const int ModuleIndexBuildBytes = 104 * 1024 * 1024;
        /// <summary>
        /// Decoded bytes of module records per byte of their module share, at most. A partition 0 declares twice its build's
        /// share resident.
        /// </summary>
        public const int ModuleIndexDecodedPerShareByte = 3;
        /// <summary>
        /// UTF-8 bytes of a build assignment's repository name, at most. A name is not empty and has no control character; an
        /// indexer treats an assignment with another name as a protocol violation.
        /// </summary>
        public const int MaxRepositoryNameBytes = 256;
    }
}

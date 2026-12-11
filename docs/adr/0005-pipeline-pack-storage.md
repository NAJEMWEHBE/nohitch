# 0005. Hardware-Keyed Append-Only Pipeline Packs

NoHitch stores compiled **Pipeline Compilation** blobs in hardware- and driver-keyed append-only **Pipeline Pack** shard files backed by an in-memory key index, replacing the previous one-file-per-pipeline layout (`blobs/<2hex>/<30hex>`). Integrity checksums are computed on compile workers before enqueueing so writes never stall the worker pool, incomplete trailing records are ignored safely after a crash, and existing legacy `blobs/` files remain readable as a fallback while new entries write into packs.

## Considered Options

- **D3D12 `ID3D12PipelineLibrary`:** Previously removed because saving rewrote the entire multi-gigabyte archive (5.35 GB, >79 s) and lost all progress if a session ended before save.
- **One file per pipeline with more writer threads:** Avoids full-archive rewrites, but creating, stat-checking, and renaming 60,000–95,000 small files still triggers severe NTFS metadata and antivirus overhead on Windows and slows warm-start presence checks.
- **Single shared pack folder with full BLAKE3 on every read:** Accumulates stale blobs across GPU driver updates and adds unnecessary read-path hashing overhead when D3D12 drivers already validate blob compatibility.

## Consequences

- Warm-start presence checks hit the in-memory pack index in nanoseconds before acquiring a **Commit Budget** slot, building a root signature, or decoding shaders — turning warm-start verification from tens of seconds into ~1–2 seconds.
- Separating packs by a compact hardware and driver fingerprint lets a GPU driver update start cleanly and lets old driver packs be pruned automatically under the configured cache size cap.
- Existing users keep their legacy `blobs/` hits on upgrade without a forced cold recompile.

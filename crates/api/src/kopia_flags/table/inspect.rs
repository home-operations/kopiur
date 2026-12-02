//! Flag tables for Read-only inspection commands: `kopia index list` and `kopia ls`.

use super::*;

pub(in crate::kopia_flags) const INDEX_LIST: &[FlagSpec] = &[
    unmodeled(
        "summary",
        B,
        "display only; Kopiur counts index blobs from JSON",
    ),
    unmodeled(
        "superseded",
        B,
        "would count compacted index blobs too, inflating the health signal",
    ),
    unmodeled("sort", V, "display order only"),
    owned("json", B, JSON),
];

pub(in crate::kopia_flags) const LS: &[FlagSpec] = &[
    short(
        unmodeled(
            "long",
            B,
            "display only; Kopiur only asks whether the path resolves",
        ),
        'l',
    ),
    short(
        unmodeled(
            "human-readable",
            B,
            "display only; Kopiur only asks whether the path resolves",
        ),
        'h',
    ),
    short(
        unmodeled(
            "recursive",
            B,
            "would walk the whole subtree just to answer whether the path is a directory",
        ),
        'r',
    ),
    short(
        unmodeled(
            "show-object-id",
            B,
            "display only; Kopiur only asks whether the path resolves",
        ),
        'o',
    ),
    unmodeled(
        "error-summary",
        B,
        "display only; Kopiur only asks whether the path resolves",
    ),
];

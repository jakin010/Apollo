// Errors name a hash by its place in the request, never by the hash itself,
// so that hashes stay out of logs that record errors.

use apollo_domain as dom;
use apollo_engine::ListVersion;
use apollo_proto as pb;

/// Most hashes one `AddHashes`, `RemoveHashes` or `AddTaskHashes` may carry
/// (or, for `AddTaskHashes`, select). With the longest references that is
/// about 1.7 MB, well under gRPC's 4 MiB message limit.
pub(super) const MAX_HASH_BATCH: usize = apollo_engine::BLOCKLIST_WRITE_MAX;
/// Longest accepted `BlockedHash.reference`, in bytes.
pub(super) const MAX_REFERENCE: usize = 256;
/// `ListHashes` page sizes.
pub(super) const DEFAULT_HASH_PAGE: usize = 1_000;
pub(super) const MAX_HASH_PAGE: usize = 5_000;

/// A `Blocklist` request's `list`.
pub(crate) fn list_name(list: &str) -> Result<dom::ListName, String> {
    if list.is_empty() {
        return Err("`list` is empty".into());
    }
    list.parse().map_err(|e| format!("`list`: {e}"))
}

/// An `AddHashes` request's entries: hashes normalized (lowercase), each once,
/// references at most [`MAX_REFERENCE`] bytes, at most [`MAX_HASH_BATCH`].
pub(crate) fn hashes_from_proto(
    hashes: Vec<pb::BlockedHash>,
) -> Result<Vec<dom::BlockedHash>, String> {
    check_batch(hashes.len())?;
    let mut seen = std::collections::HashSet::with_capacity(hashes.len());
    hashes
        .into_iter()
        .enumerate()
        .map(|(i, h)| {
            let hash = parse_hash(i, &h.hash, &mut seen)?;
            if h.reference.len() > MAX_REFERENCE {
                return Err(format!(
                    "hashes[{i}]: `reference` is over {MAX_REFERENCE} bytes"
                ));
            }
            Ok(dom::BlockedHash {
                hash,
                category: h.category,
                reference: (!h.reference.is_empty()).then_some(h.reference),
            })
        })
        .collect()
}

/// A `RemoveHashes` request's hashes, as [`hashes_from_proto`] checks them.
pub(crate) fn removals_from_proto(hashes: &[String]) -> Result<Vec<String>, String> {
    check_batch(hashes.len())?;
    let mut seen = std::collections::HashSet::with_capacity(hashes.len());
    hashes
        .iter()
        .enumerate()
        .map(|(i, h)| parse_hash(i, h, &mut seen))
        .collect()
}

fn check_batch(n: usize) -> Result<(), String> {
    match n {
        0 => Err("`hashes` is empty".into()),
        n if n > MAX_HASH_BATCH => Err(format!(
            "{n} hashes in one call; send at most {MAX_HASH_BATCH}"
        )),
        _ => Ok(()),
    }
}

/// `hashes[i]` normalized, unless it isn't a PDQ hash or `seen` has it.
fn parse_hash(
    i: usize, hash: &str, seen: &mut std::collections::HashSet<dom::PdqHex>,
) -> Result<String, String> {
    let hash: dom::PdqHex = hash.parse().map_err(|e| format!("hashes[{i}] is {e}"))?;
    if !seen.insert(hash.clone()) {
        return Err(format!("hashes[{i}] repeats an earlier hash"));
    }
    Ok(hash.into())
}

/// A `RemoveByReference` request's reference: 1 to [`MAX_REFERENCE`] bytes.
pub(crate) fn removal_reference(reference: String) -> Result<String, String> {
    if reference.is_empty() {
        return Err("`reference` is empty".into());
    }
    if reference.len() > MAX_REFERENCE {
        return Err(format!("`reference` is over {MAX_REFERENCE} bytes"));
    }
    Ok(reference)
}

/// A `GetHash` request's hash, normalized (lowercase).
pub(crate) fn lookup_hash(hash: &str) -> Result<dom::PdqHex, String> {
    hash.parse().map_err(|e| format!("`hash` is {e}"))
}

/// A `ListHashes` request's page: the hash to start after (from
/// `page_token`) and the page size.
pub(crate) fn hash_page(
    page_token: &str, page_size: u32,
) -> Result<(Option<dom::PdqHex>, usize), String> {
    let limit = match page_size as usize {
        0 => DEFAULT_HASH_PAGE,
        n => n.min(MAX_HASH_PAGE),
    };
    let after = if page_token.is_empty() {
        None
    } else {
        Some(page_token.parse().map_err(|_| "invalid `page_token`")?)
    };
    Ok((after, limit))
}

/// A `ListHashes` page from up to `limit + 1` entries read: the first `limit`,
/// and the `next_page_token` (the last hash returned) when there were more.
pub(crate) fn hash_page_to_proto(
    mut entries: Vec<dom::BlockedHash>, limit: usize, version: u64,
) -> pb::ListHashesResponse {
    let more = entries.len() > limit;
    entries.truncate(limit);
    let next_page_token = match entries.last() {
        Some(last) if more => last.hash.clone(),
        _ => String::new(),
    };
    pb::ListHashesResponse {
        hashes: entries.into_iter().map(blocked_hash_to_proto).collect(),
        next_page_token,
        version,
    }
}

/// A list entry, as `ListHashes` and `GetHash` return it.
pub(crate) fn blocked_hash_to_proto(e: dom::BlockedHash) -> pb::BlockedHash {
    pb::BlockedHash {
        hash: e.hash,
        category: e.category,
        reference: e.reference.unwrap_or_default(),
    }
}

/// A list's header, as `CreateList` and `GetVersion` return it.
pub(crate) fn list_info_to_proto(header: dom::ListHeader) -> pb::BlocklistInfo {
    pb::BlocklistInfo {
        version: header.version,
        count: header.count,
        epoch: header.epoch,
    }
}

/// A write's outcome, as `AddHashes`, `RemoveHashes`, `RemoveByReference`
/// and `AddTaskHashes` return it.
pub(crate) fn list_version_to_proto(written: &ListVersion) -> pb::WriteHashesResponse {
    pb::WriteHashesResponse {
        version: written.version,
        changed: written.changed,
    }
}

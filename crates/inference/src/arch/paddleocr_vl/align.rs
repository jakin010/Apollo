use super::line::Line;

/// Lines of different bands at least this similar are the same text.
const SAME_TEXT: f64 = 0.6;

/// A line as [`Line::align`] sees it: its text (as compared) and its score.
pub(super) type Seen<'a> = (&'a [char], f32);

/// Which copy of a pair a band's edge cut.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Cut {
    Upper,
    Lower,
}

/// A pair's weight as copies of one line, and its cut copy (none for the same
/// text).
type Pairing = (f64, Option<Cut>);

/// What a line inside the overlap of two bands costs an alignment when the
/// other band has no copy of it (missed, or cut beyond recognition). Above
/// half a copy's weight, so that skipping a line on each side never buys a
/// copy (a repeated name, "Bob", must not pair across real lines).
const MISSED: f64 = 1.5;

/// A copy whose least likely token is less likely than this reads garbled.
/// Lines cut through their glyphs by a band's edge scored 0.18–0.24 in our
/// tests; whole lines of real text never under 0.42.
pub(super) const GARBLED: f32 = 0.35;

impl Line {
    /// Whether `upper[i]` and `lower[j]` (neighbouring bands) are copies of one
    /// line: its weight, and which copy is cut (none for the same text). The same
    /// text weighs 3. Only a line at the edge where the overlap is cut
    /// (`upper`'s last, `lower`'s first) can read imperfectly, so only there may
    /// a copy be a fragment of the other (weight 1 + its share), or near-equal and
    /// garbled (weight 1 + similarity). Elsewhere a look-alike ("Round 1",
    /// "Round 2") is another line.
    fn copy_weight(upper: &[Seen<'_>], lower: &[Seen<'_>], i: usize, j: usize) -> Option<Pairing> {
        let ((a, a_score), (b, b_score)) = (upper[i], lower[j]);
        if a == b {
            return Some((3.0, None));
        }
        let (at_bottom, at_top) = (i + 1 == upper.len(), j == 0);
        if at_bottom && is_fragment(a, b) {
            return Some((1.0 + a.len() as f64 / b.len() as f64, Some(Cut::Upper)));
        }
        if at_top && is_fragment(b, a) {
            return Some((1.0 + b.len() as f64 / a.len() as f64, Some(Cut::Lower)));
        }
        // The garbled copy is the less sure one, and must be at its edge.
        let (garbled, at_edge, side) = if a_score <= b_score {
            (a_score, at_bottom, Cut::Upper)
        } else {
            (b_score, at_top, Cut::Lower)
        };
        if !at_edge || garbled >= GARBLED {
            return None;
        }
        let sim = similarity(a, b);
        (sim >= SAME_TEXT).then_some((1.0 + sim, Some(side)))
    }

    /// The copies between the lines of a band (`upper`, in reading order) and of
    /// the band below it (`lower`), as `(i, j, weight, cut)`. The bands overlap at
    /// `upper`'s end and `lower`'s start, so the pairs are in order in both (two
    /// lines' copies never cross), `upper`'s lines above its first copy and
    /// `lower`'s below its last are free, and any other line without a copy
    /// costs [`MISSED`]. The pairs ([`Self::copy_weight`]) maximize their weight less
    /// those costs; none when no pair is worth it. Linear in the pairs
    /// considered: the costs are linear in the lines skipped, so the best earlier
    /// alignment is a running maximum.
    pub(super) fn align(
        upper: &[Seen<'_>], lower: &[Seen<'_>],
    ) -> Vec<(usize, usize, f64, Option<Cut>)> {
        type Pair = (usize, usize);
        // An alignment's score with its last pair (or the pair before it).
        type Step = (f64, Option<Pair>);
        let (n, m) = (upper.len(), lower.len());
        let mut weight: Vec<Vec<Option<Pairing>>> = vec![vec![None; m]; n];
        // For each pair: the best alignment ending with it, and the pair before.
        let mut cell: Vec<Vec<Option<Step>>> = vec![vec![None; m]; n];
        // For each pair: the best alignment ending at or before it in both bands,
        // its score raised by the cost of the lines before it (so continuing it
        // from any later pair subtracts one linear term), and its last pair.
        let mut prefix: Vec<Vec<Option<(f64, Pair)>>> = vec![vec![None; m]; n];
        let mut top: Step = (0.0, None);
        for i in 0..n {
            for j in 0..m {
                weight[i][j] = Self::copy_weight(upper, lower, i, j);
                if let Some((w, _)) = weight[i][j] {
                    // As the first pair: `lower`'s lines above `j` have no copy.
                    let mut base: Step = (-MISSED * j as f64, None);
                    if i > 0
                        && j > 0
                        && let Some((k, at)) = prefix[i - 1][j - 1]
                    {
                        // The lines between the two pairs have no copy.
                        let go_on = k - MISSED * (i + j - 2) as f64;
                        if go_on > base.0 {
                            base = (go_on, Some(at));
                        }
                    }
                    let here = base.0 + w;
                    cell[i][j] = Some((here, base.1));
                    // As the last pair: `upper`'s lines below `i` have no copy.
                    let total = here - MISSED * (n - 1 - i) as f64;
                    if total > top.0 {
                        top = (total, Some((i, j)));
                    }
                }
                let own = cell[i][j].map(|(score, _)| (score + MISSED * (i + j) as f64, (i, j)));
                let up = if i > 0 { prefix[i - 1][j] } else { None };
                let left = if j > 0 { prefix[i][j - 1] } else { None };
                prefix[i][j] = [own, up, left]
                    .into_iter()
                    .flatten()
                    .reduce(|a, b| if b.0 > a.0 { b } else { a });
            }
        }
        let mut pairs = Vec::new();
        let mut at = top.1;
        while let Some((i, j)) = at {
            let (w, cut) = weight[i][j].expect("a pair has a weight");
            pairs.push((i, j, w, cut));
            at = cell[i][j].and_then(|(_, prev)| prev);
        }
        pairs.reverse();
        pairs
    }
}

/// Whether `part` is what a band's edge leaves of `line` when it cuts through
/// slanted text: its start or its end, at least a third of it (a short word
/// that merely ends a longer line, like "lol", is a line of its own).
pub(super) fn is_fragment(part: &[char], line: &[char]) -> bool {
    part.len() <= line.len()
        && part.len() * 3 >= line.len()
        && (line.starts_with(part) || line.ends_with(part))
}

/// 1 minus the edit distance over the longer length: 1 for equal strings.
pub(super) fn similarity(a: &[char], b: &[char]) -> f64 {
    let longest = a.len().max(b.len());
    if longest == 0 {
        return 1.0;
    }
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        current[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitution = previous[j] + usize::from(ca != cb);
            current[j + 1] = substitution.min(previous[j + 1] + 1).min(current[j] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    1.0 - previous[b.len()] as f64 / longest as f64
}

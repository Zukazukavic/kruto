//! Borrowed pieces of a translator source, after zero or more inverse edits.
//! Recipe offsets refer to the logical source produced by the previous recipe.
use blake3::Hasher;

pub(crate) type Recipe = (usize, &'static str, &'static [(usize, usize, &'static str)]);
const GLOBAL_FENCE: &[Recipe] = include!("global_fence.rs");

pub(crate) struct Source(Vec<&'static [u8]>);

impl Source {
    pub(crate) fn for_fence(text: &'static str, fence_global: bool) -> Self {
        let mut source = Self(vec![text.as_bytes()]);
        if !fence_global {
            source.undo(GLOBAL_FENCE);
        }
        source
    }

    fn len(&self) -> usize {
        self.0.iter().map(|p| p.len()).sum()
    }

    fn feed(&self, hash: &mut Hasher) {
        for piece in &self.0 {
            hash.update(piece);
        }
    }

    pub(crate) fn feed_prefixed(&self, hash: &mut Hasher) {
        hash.update(&(self.len() as u64).to_le_bytes());
        self.feed(hash);
    }

    // Return the boundary's index, splitting a borrowed slice if necessary.
    fn split(&mut self, mut offset: usize) -> usize {
        for i in 0..self.0.len() {
            if offset == 0 {
                return i;
            }
            let piece = self.0[i];
            if offset < piece.len() {
                let (left, right) = piece.split_at(offset);
                self.0[i] = left;
                self.0.insert(i + 1, right);
                return i + 1;
            }
            offset -= piece.len();
        }
        assert_eq!(offset, 0, "inverse edit outside source");
        self.0.len()
    }

    pub(crate) fn undo(&mut self, recipes: &[Recipe]) {
        for &(len, digest, edits) in recipes {
            if self.len() != len {
                continue;
            }
            let mut hash = Hasher::new();
            self.feed(&mut hash);
            if hash.finalize().to_hex().as_str() != digest {
                continue;
            }
            for &(start, end, old) in edits.iter().rev() {
                let start = self.split(start);
                let end = self.split(end);
                self.0
                    .splice(start..end, (!old.is_empty()).then_some(old.as_bytes()));
            }
            break;
        }
    }
}

#[test]
fn inverse_edits_borrow_unchanged_source_and_replacement() {
    let input = "abcd0123efgh";
    const OLD: &str = "xyz";
    let mut source = Source::for_fence(input, true);
    source.undo(&[(
        input.len(),
        "6d6570c72b28e6db9663de6bfb3d3bbb04506d31bbaf4add5a5f28da51f3ff89",
        &[(4, 8, OLD)],
    )]);
    let expected = [
        &input.as_bytes()[..4],
        OLD.as_bytes(),
        &input.as_bytes()[8..],
    ];
    assert_eq!(source.0.len(), expected.len());
    for (piece, expected) in source.0.iter().zip(expected) {
        assert!(std::ptr::eq(*piece, expected));
    }
}

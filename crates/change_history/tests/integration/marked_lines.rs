//! `marked_lines` must give the same marks as `line_states` on text that breaks
//! lines only with `\n`, through random edits, undo, redo, save points and clears.

use crate::common::{Driver, check_marked_lines};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }

    fn below(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next() % bound as u64) as usize
        }
    }
}

fn floor_boundary(text: &str, mut offset: usize) -> usize {
    offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

#[test]
fn marked_lines_match_line_states() {
    const PIECES: [&str; 8] = ["a", "bc", "\n", "x\ny", "\n\n", "é", "😀\n", "line\n"];

    for seed in 0..200u64 {
        let mut rng = Rng(seed.wrapping_add(1));
        let mut driver = Driver::new();
        driver.change(0, 0, "one\ntwo\nthree\n");
        driver.clear();

        for _step in 0..150 {
            let text = driver.text.clone();
            match rng.below(10) {
                0..=3 => {
                    let offset = floor_boundary(&text, rng.below(text.len() + 1));
                    let piece = PIECES[rng.below(PIECES.len())];
                    driver.change(offset, 0, piece);
                }
                4..=5 => {
                    let start = floor_boundary(&text, rng.below(text.len() + 1));
                    let end = floor_boundary(&text, start + rng.below(6));
                    let piece = if rng.below(2) == 0 {
                        ""
                    } else {
                        PIECES[rng.below(PIECES.len())]
                    };
                    driver.change(start, end - start, piece);
                }
                6 => {
                    driver.undo();
                }
                7 => {
                    driver.redo();
                }
                8 => driver.history.set_save_point(),
                _ => {
                    if rng.below(8) == 0 {
                        driver.clear();
                    } else {
                        driver.undo();
                        driver.undo();
                    }
                }
            }
            check_marked_lines(&driver);
        }
    }
}

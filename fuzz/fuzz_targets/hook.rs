//! A shell line as the hook reads it. The hook puts words before a program and trusts that nothing else
//! changes, so a line with a word more has to be read as the same commands with that word in its place.
#![no_main]
#![allow(dead_code)]

#[path = "../../crates/evenkeel/src/cmd/hook/shell.rs"]
mod shell;

use libfuzzer_sys::fuzz_target;
use shell::{Word, commands};

fuzz_target!(|line: &str| {
    let Some(read) = commands(line) else { return };
    for (i, words) in read.iter().enumerate().take(8) {
        for (k, word) in words.iter().enumerate().take(4) {
            let mut longer = line.to_owned();
            longer.insert_str(word.at, "x ");
            let mut again = commands(&longer).expect("a word more, and it is not understood");
            assert_eq!(again.len(), read.len(), "{longer:?}");
            assert_eq!(again[i].remove(k).text, "x", "{longer:?}");
            for (a, b) in again.iter().zip(&read) {
                // The text of a word that holds a command's output may have the new word in it.
                let same = |(a, b): (&Word, &Word)| a.text == b.text || !b.exact;
                assert!(a.len() == b.len() && a.iter().zip(b).all(same), "{longer:?}");
            }
        }
    }
});

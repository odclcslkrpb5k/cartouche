//! Which files Left/Right visit (docs/plan.md §4.5, §4.8): the folder of the file opened, or the
//! files given, in natural order, images only by content.

use std::cmp::Ordering;
use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// The run of digits in `s` starting at `from`, without leading zeros, and the index after it.
fn digit_run(s: &[u8], from: usize) -> (&[u8], usize) {
    let tail = s.get(from..).unwrap_or_default();
    let len = tail.iter().take_while(|c| c.is_ascii_digit()).count();
    let zeros = tail.iter().take(len).take_while(|&&c| c == b'0').count();
    (tail.get(zeros..len).unwrap_or_default(), from.saturating_add(len))
}

/// Natural, case-folded order over raw name bytes: digit runs compare as numbers (`img2` before
/// `img10`), letters without case (ASCII); ties go to the raw bytes, so the order is total and
/// names that are not UTF-8 sort too.
pub(crate) fn natural_cmp(a: &[u8], b: &[u8]) -> Ordering {
    let (mut i, mut j) = (0, 0);
    while let (Some(&x), Some(&y)) = (a.get(i), b.get(j)) {
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let ((ra, next_i), (rb, next_j)) = (digit_run(a, i), digit_run(b, j));
            let (na, nb) = (ra, rb);
            let by_value = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
            if by_value != Ordering::Equal {
                return by_value;
            }
            (i, j) = (next_i, next_j);
            continue;
        }
        let by_letter = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
        if by_letter != Ordering::Equal {
            return by_letter;
        }
        (i, j) = (i.saturating_add(1), j.saturating_add(1));
    }
    let rest = |s: &[u8], k: usize| s.len().saturating_sub(k);
    rest(a, i).cmp(&rest(b, j)).then_with(|| a.cmp(b))
}

/// Whether a name is hidden (starts with a dot).
fn hidden(name: &OsStr) -> bool {
    name.as_bytes().first() == Some(&b'.')
}

/// Whether the file at `path` is an image by its content: a regular file whose first 4 KiB the
/// format registry recognises (TGA, which has no magic, also by its extension). Directories,
/// devices, FIFOs and unreadable files are never opened past their metadata.
pub(crate) fn sniffs_as_image(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    if !meta.is_file() {
        return false;
    }
    let Ok(file) = std::fs::File::open(path) else { return false };
    let mut head = Vec::with_capacity(4096);
    if file.take(4096).read_to_end(&mut head).is_err() {
        return false;
    }
    let extension = cartouche_formats::extension_of(path);
    cartouche_formats::sniff_named(&head, extension.as_deref()).is_some()
}

/// The navigation set and where the viewer is in it.
#[derive(Debug)]
pub(crate) struct Navigation {
    /// In order; the current file is always among them, image or not.
    entries: Vec<PathBuf>,
    /// Per entry: `None` until sniffed, then whether it is an image.
    image: Vec<Option<bool>>,
    current: usize,
    /// The files given, to list the folder again on wrap-around.
    given: Vec<PathBuf>,
}

/// Which way to step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Next,
    Previous,
    First,
    Last,
}

impl Navigation {
    /// The navigation set for the files given: with one, its folder (the folder the path names,
    /// so a symlink's own, not its target's), regular files only, hidden ones only if it is
    /// hidden itself; with several, those files in the order given.
    pub(crate) fn new(files: &[PathBuf]) -> Self {
        let (entries, current) = match files {
            [one] => Self::folder_of(one),
            many => (many.to_vec(), 0),
        };
        let image = entries.iter().map(|_| None).collect();
        Self { entries, image, current, given: files.to_vec() }
    }

    /// Sniffs every entry not yet sniffed (the background pass, after the first frame).
    pub(crate) fn sniff_all(&mut self) {
        for i in 0..self.entries.len() {
            self.is_image(i);
        }
    }

    /// Takes `other`'s listing (a newer one, or the background pass's), keeping what either
    /// knows of each file and staying on the current file.
    pub(crate) fn adopt(&mut self, mut other: Self) {
        let current = self.entries.get(self.current).cloned();
        for (path, known) in other.entries.iter().zip(other.image.iter_mut()) {
            if known.is_none()
                && let Some(i) = self.entries.iter().position(|p| p == path)
            {
                *known = self.image.get(i).copied().flatten();
            }
        }
        other.current = current
            .and_then(|c| other.entries.iter().position(|p| *p == c))
            .unwrap_or(other.current);
        *self = other;
    }

    /// `(position, count)` among the images, once every entry has been sniffed and the current
    /// file is one of them (the `12/48` of the title); `None` until then.
    pub(crate) fn position(&self) -> Option<(usize, usize)> {
        if self.image.iter().any(Option::is_none) {
            return None;
        }
        let images: Vec<usize> = self
            .image
            .iter()
            .enumerate()
            .filter(|(_, k)| **k == Some(true))
            .map(|(i, _)| i)
            .collect();
        let at = images.iter().position(|&i| i == self.current)?;
        Some((at.saturating_add(1), images.len()))
    }

    /// How many files the set holds, images or not.
    pub(crate) fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Marks the current file as gone (deleted since it was listed), so steps pass it by.
    pub(crate) fn forget_current(&mut self) {
        if let Some(slot) = self.image.get_mut(self.current) {
            *slot = Some(false);
        }
    }

    fn folder_of(file: &Path) -> (Vec<PathBuf>, usize) {
        let parent = match file.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => PathBuf::from("."),
        };
        let Some(own) = file.file_name() else { return (vec![file.to_path_buf()], 0) };
        let show_hidden = hidden(own);
        let mut names: Vec<std::ffi::OsString> = std::fs::read_dir(&parent)
            .map(|dir| {
                dir.filter_map(Result::ok)
                    .map(|e| e.file_name())
                    .filter(|n| show_hidden || !hidden(n) || n == own)
                    .filter(|n| {
                        n == own || std::fs::metadata(parent.join(n)).is_ok_and(|m| m.is_file())
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !names.iter().any(|n| n == own) {
            names.push(own.to_os_string());
        }
        names.sort_by(|a, b| natural_cmp(a.as_bytes(), b.as_bytes()));
        let current = names.iter().position(|n| n == own).unwrap_or(0);
        // The file as given (its own spelling), the others beside it.
        let entries = names
            .into_iter()
            .map(|n| if n == own { file.to_path_buf() } else { parent.join(n) })
            .collect();
        (entries, current)
    }

    /// The file shown now.
    #[cfg(test)]
    pub(crate) fn current(&self) -> &Path {
        self.entries.get(self.current).map_or(Path::new(""), PathBuf::as_path)
    }

    /// Whether entry `i` is an image, sniffing it now if it has not been.
    fn is_image(&mut self, i: usize) -> bool {
        let known = self.image.get(i).copied().flatten();
        known.unwrap_or_else(|| {
            let found = self.entries.get(i).is_some_and(|p| sniffs_as_image(p));
            if let Some(slot) = self.image.get_mut(i) {
                *slot = Some(found);
            }
            found
        })
    }

    /// Moves to the next image in `step`'s direction (wrapping for Next and Previous), sniffing
    /// on demand; returns its path, or `None` if no other entry is an image.
    pub(crate) fn step(&mut self, step: Step) -> Option<PathBuf> {
        let n = self.entries.len();
        let order: Vec<usize> = match step {
            Step::Next => (1..n).map(|k| self.current.saturating_add(k) % n).collect(),
            Step::Previous => {
                (1..n).map(|k| (self.current.saturating_add(n).saturating_sub(k)) % n).collect()
            }
            Step::First => (0..n).collect(),
            Step::Last => (0..n).rev().collect(),
        };
        let found = order.into_iter().find(|&i| self.is_image(i))?;
        if found == self.current {
            return None;
        }
        // Wrapping around a folder lists it again first: files may have come or gone (§4.5).
        let wrapped = match step {
            Step::Next => found < self.current,
            Step::Previous => found > self.current,
            Step::First | Step::Last => false,
        };
        if wrapped && self.given.len() == 1 {
            self.adopt(Self::new(&self.given.clone()));
            return self.step_within(step);
        }
        self.current = found;
        self.entries.get(found).cloned()
    }

    /// Where [`Navigation::step`] would go, without moving or listing again (for prefetch);
    /// candidates are sniffed on demand as a step would.
    pub(crate) fn peek(&mut self, step: Step) -> Option<PathBuf> {
        let current = self.current;
        let found = self.step_within(step);
        self.current = current;
        found
    }

    /// As [`Navigation::step`], without listing again.
    fn step_within(&mut self, step: Step) -> Option<PathBuf> {
        let given = std::mem::take(&mut self.given);
        let found = self.step(step);
        self.given = given;
        found
    }
}

#[cfg(test)]
mod tests {
    use super::{Navigation, Step, natural_cmp};
    use std::cmp::Ordering;
    use std::path::PathBuf;

    #[test]
    fn natural_order_counts_digits_and_ignores_case() {
        let mut names: Vec<&[u8]> = vec![
            b"img10.png",
            b"IMG2.png",
            b"img1.png",
            b"a.png",
            b"img02.png",
            b"Zed",
            b"img2.png",
        ];
        names.sort_by(|a, b| natural_cmp(a, b));
        let want: Vec<&[u8]> = vec![
            b"a.png",
            b"img1.png",
            // Equal as numbers and letters: the raw bytes decide ('I' < 'i', '0' < '2').
            b"IMG2.png",
            b"img02.png",
            b"img2.png",
            b"img10.png",
            b"Zed",
        ];
        assert_eq!(names, want);
        assert_eq!(natural_cmp(b"x", b"x"), Ordering::Equal);
        assert_eq!(natural_cmp(b"x", b"x1"), Ordering::Less, "a prefix first");
        // Not UTF-8: still a total order.
        assert_eq!(natural_cmp(b"\xff1", b"\xff2"), Ordering::Less);
    }

    /// A scratch folder with these files (contents by name).
    fn folder(files: &[(&str, &[u8])]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cartouche-folder-{}-{}",
            std::process::id(),
            files.len()
        ));
        if dir.exists() {
            std::fs::remove_dir_all(&dir).unwrap();
        }
        std::fs::create_dir_all(&dir).unwrap();
        for (name, bytes) in files {
            std::fs::write(dir.join(name), bytes).unwrap();
        }
        dir
    }

    const QOI: &[u8] = b"qoif\0\0\0\x01\0\0\0\x01\x03\0\0\0\0\0\0\0\0\x01";

    #[test]
    fn left_and_right_visit_images_by_content_in_natural_order_and_wrap() {
        let dir = folder(&[
            ("img10.qoi", QOI),
            ("img2.qoi", QOI),
            ("notes.qoi", b"just text, whatever the extension"),
            (".hidden.qoi", QOI),
            ("img1.qoi", QOI),
        ]);
        std::fs::create_dir_all(dir.join("sub.qoi")).unwrap();
        let mut nav = Navigation::new(&[dir.join("img2.qoi")]);
        let name =
            |p: Option<PathBuf>| p.map(|p| p.file_name().unwrap().to_string_lossy().into_owned());
        assert_eq!(name(nav.step(Step::Next)), Some("img10.qoi".into()), "notes is not an image");
        assert_eq!(
            name(nav.step(Step::Next)),
            Some("img1.qoi".into()),
            "wraps, hidden and folders left out"
        );
        assert_eq!(name(nav.step(Step::Previous)), Some("img10.qoi".into()));
        assert_eq!(name(nav.step(Step::First)), Some("img1.qoi".into()));
        assert_eq!(name(nav.step(Step::First)), None, "already there");
        assert_eq!(name(nav.step(Step::Last)), Some("img10.qoi".into()));
        // A hidden file opened by name brings the hidden files in.
        let mut hidden = Navigation::new(&[dir.join(".hidden.qoi")]);
        assert_eq!(name(hidden.step(Step::Next)), Some("img1.qoi".into()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_position_shows_once_all_are_sniffed_and_wrapping_lists_again() {
        let dir = folder(&[("a.qoi", QOI), ("b.txt", b"text"), ("c.qoi", QOI)]);
        let mut nav = Navigation::new(&[dir.join("a.qoi")]);
        assert_eq!(nav.position(), None, "not sniffed yet");
        // The background pass, adopted.
        let mut pass = Navigation::new(&[dir.join("a.qoi")]);
        pass.sniff_all();
        nav.adopt(pass);
        assert_eq!(nav.position(), Some((1, 2)));
        assert_eq!(nav.step(Step::Next), Some(dir.join("c.qoi")));
        assert_eq!(nav.position(), Some((2, 2)));
        // A new file appears; wrapping lists the folder again and finds it.
        std::fs::write(dir.join("d.qoi"), QOI).unwrap();
        assert_eq!(nav.step(Step::Next), Some(dir.join("d.qoi")), "listed again on wrap-around");
        // A file deleted since: forgotten, and steps pass it by.
        std::fs::remove_file(dir.join("a.qoi")).unwrap();
        nav.adopt(Navigation::new(&[dir.join("d.qoi")]));
        assert_eq!(nav.step(Step::Next), Some(dir.join("c.qoi")), "a is gone: wraps past it to c");
        nav.forget_current();
        assert_eq!(nav.peek(Step::Next), Some(dir.join("d.qoi")), "a peek");
        assert_eq!(nav.peek(Step::Previous), Some(dir.join("d.qoi")), "a peek does not move");
        assert_eq!(nav.step(Step::Next), Some(dir.join("d.qoi")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn several_files_given_are_the_set_in_their_order() {
        let dir = folder(&[("b.qoi", QOI), ("a.qoi", QOI), ("c.qoi", QOI)]);
        let given = [dir.join("c.qoi"), dir.join("a.qoi")];
        let mut nav = Navigation::new(&given);
        assert_eq!(nav.current(), given[0]);
        assert_eq!(nav.step(Step::Next), Some(given[1].clone()));
        assert_eq!(nav.step(Step::Next), Some(given[0].clone()), "b was not given");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

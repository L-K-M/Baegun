use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

/// Validates paths supplied by the window before conversion work starts.
///
/// The desktop UI names a source book and a target EPUB path. Keep that
/// contract narrow: an existing PDF/CBZ input, and an `.epub` output named after
/// the input (optionally `-N` for a same-name collision) directly inside an
/// existing directory.
pub(crate) fn validate_conversion_paths(
    input: &Path,
    output: Option<&Path>,
) -> Result<(PathBuf, PathBuf), String> {
    validate_input_path(input)?;

    let default_output = input.with_extension("epub");
    let output = output.unwrap_or(&default_output);
    validate_output_path(input, output)?;

    Ok((input.to_path_buf(), output.to_path_buf()))
}

fn validate_input_path(input: &Path) -> Result<(), String> {
    if input.as_os_str().is_empty() {
        return Err("Input path is empty.".to_string());
    }
    if !input.is_absolute() {
        return Err(format!("Input path must be absolute: {}", input.display()));
    }

    let extension = input
        .extension()
        .and_then(OsStr::to_str)
        .map(str::to_ascii_lowercase);
    if !matches!(extension.as_deref(), Some("pdf" | "cbz")) {
        return Err(format!(
            "Input must be a .pdf or .cbz file: {}",
            input.display()
        ));
    }

    let metadata = fs::metadata(input).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            format!("Input file does not exist: {}", input.display())
        } else {
            format!("Cannot read input file '{}': {error}", input.display())
        }
    })?;
    if !metadata.is_file() {
        return Err(format!(
            "Input path is not a regular file: {}",
            input.display()
        ));
    }

    Ok(())
}

fn validate_output_path(input: &Path, output: &Path) -> Result<(), String> {
    if output.as_os_str().is_empty() {
        return Err("Output path is empty.".to_string());
    }
    if !output.is_absolute() {
        return Err(format!(
            "Output path must be absolute: {}",
            output.display()
        ));
    }

    let input_stem = input
        .file_stem()
        .and_then(OsStr::to_str)
        .filter(|stem| !stem.is_empty())
        .ok_or_else(|| format!("Input file has no usable name: {}", input.display()))?;
    let output_name = output
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| format!("Output path has no file name: {}", output.display()))?;

    if !is_expected_output_name(input_stem, output_name) {
        return Err(format!(
            "Output EPUB must be named after the input book ('{input_stem}.epub'): {}",
            output.display()
        ));
    }

    let parent = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| format!("Output path has no parent directory: {}", output.display()))?;
    match fs::metadata(parent) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return Err(format!(
                "Output parent is not a directory: {}",
                parent.display()
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // The output directory may be created during publication; make sure
            // no existing ancestor is a non-directory that would make that fail.
            let mut ancestor = parent.parent();
            while let Some(candidate) = ancestor {
                match fs::metadata(candidate) {
                    Ok(metadata) if metadata.is_dir() => break,
                    Ok(_) => {
                        return Err(format!(
                            "Output parent '{}' is inside a non-directory '{}'",
                            parent.display(),
                            candidate.display()
                        ));
                    }
                    Err(ancestor_error)
                        if ancestor_error.kind() == std::io::ErrorKind::NotFound =>
                    {
                        ancestor = candidate.parent();
                    }
                    Err(ancestor_error) => {
                        return Err(format!(
                            "Cannot inspect output directory '{}': {ancestor_error}",
                            parent.display()
                        ));
                    }
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotADirectory => {
            return Err(format!(
                "Output parent '{}' is inside a non-directory",
                parent.display()
            ));
        }
        Err(error) => {
            return Err(format!(
                "Cannot inspect output directory '{}': {error}",
                parent.display()
            ));
        }
    }

    match fs::metadata(output) {
        Ok(metadata) if metadata.is_dir() => {
            Err(format!("Output path is a directory: {}", output.display()))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "Cannot inspect output path '{}': {error}",
            output.display()
        )),
    }
}

fn is_expected_output_name(input_stem: &str, output_name: &str) -> bool {
    let expected = format!("{input_stem}.epub");
    if output_name == expected {
        return true;
    }

    let prefix = format!("{input_stem}-");
    let Some(rest) = output_name.strip_prefix(&prefix) else {
        return false;
    };
    let Some(counter) = rest.strip_suffix(".epub") else {
        return false;
    };
    !counter.is_empty() && counter.bytes().all(|byte| byte.is_ascii_digit())
}

/// Validates a path used only for a local, read-only estimate.
pub(crate) fn validate_estimate_path(path: &Path) -> Result<(), String> {
    if path.as_os_str().is_empty() || !path.is_absolute() {
        return Err(format!(
            "Estimate path must be absolute: {}",
            path.display()
        ));
    }
    let metadata = fs::metadata(path)
        .map_err(|error| format!("Cannot read estimate path '{}': {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!(
            "Estimate path is not a regular file: {}",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::validate_conversion_paths;
    use std::fs;
    use std::path::PathBuf;

    fn workspace() -> tempfile::TempDir {
        tempfile::tempdir().expect("temporary directory should be created")
    }

    fn create_input(directory: &std::path::Path, name: &str) -> PathBuf {
        let path = directory.join(name);
        fs::write(&path, b"%PDF-1.4\n% fixture\n").expect("input fixture should be written");
        path
    }

    #[test]
    fn accepts_matching_output_names_and_collision_suffixes() {
        let directory = workspace();
        let input = create_input(directory.path(), "Übung book.pdf");
        let output = directory.path().join("Übung book.epub");

        let (resolved_input, resolved_output) =
            validate_conversion_paths(&input, Some(&output)).expect("matching path should pass");
        assert_eq!(resolved_input, input);
        assert_eq!(resolved_output, output);

        let suffixed = directory.path().join("Übung book-2.epub");
        validate_conversion_paths(&input, Some(&suffixed))
            .expect("collision suffix should be accepted");
    }

    #[test]
    fn default_output_is_derived_from_input() {
        let directory = workspace();
        let input = create_input(directory.path(), "comic.cbz");

        let (_, output) =
            validate_conversion_paths(&input, None).expect("default output should pass");
        assert_eq!(output, directory.path().join("comic.epub"));
    }

    #[test]
    fn rejects_other_extensions_names_and_relative_paths() {
        let directory = workspace();
        let input = create_input(directory.path(), "book.pdf");

        let wrong_extension = directory.path().join("book.txt");
        assert!(validate_conversion_paths(&input, Some(&wrong_extension))
            .expect_err("non-epub output should be rejected")
            .contains("named after the input book"));

        let wrong_stem = directory.path().join("other.epub");
        assert!(validate_conversion_paths(&input, Some(&wrong_stem))
            .expect_err("unrelated output name should be rejected")
            .contains("named after the input book"));

        let bad_suffix = directory.path().join("book-backup.epub");
        assert!(validate_conversion_paths(&input, Some(&bad_suffix))
            .expect_err("non-numeric suffix should be rejected")
            .contains("named after the input book"));

        let relative = PathBuf::from("out/book.epub");
        assert!(validate_conversion_paths(&input, Some(&relative))
            .expect_err("relative output should be rejected")
            .contains("must be absolute"));

        let relative_input = PathBuf::from("book.pdf");
        assert!(validate_conversion_paths(&relative_input, None)
            .expect_err("relative input should be rejected")
            .contains("must be absolute"));
    }

    #[test]
    fn allows_new_output_directory_but_rejects_non_directory_parent_and_directory_target() {
        let directory = workspace();
        let input = create_input(directory.path(), "book.pdf");

        let missing_parent = directory.path().join("missing").join("book.epub");
        validate_conversion_paths(&input, Some(&missing_parent))
            .expect("a new output directory inside an existing directory should be allowed");

        let parent_file = directory.path().join("not-a-directory");
        fs::write(&parent_file, b"x").expect("parent fixture should be written");
        let under_file = parent_file.join("book.epub");
        assert!(validate_conversion_paths(&input, Some(&under_file))
            .expect_err("non-directory parent should be rejected")
            .contains("not a directory"));

        let deeper = parent_file.join("nested").join("book.epub");
        assert!(validate_conversion_paths(&input, Some(&deeper))
            .expect_err("a non-directory ancestor should be rejected")
            .contains("inside a non-directory"));

        let output_dir = directory.path().join("book.epub");
        fs::create_dir(&output_dir).expect("output directory fixture should be created");
        assert!(validate_conversion_paths(&input, Some(&output_dir))
            .expect_err("existing output directory should be rejected")
            .contains("is a directory"));
    }

    #[test]
    fn rejects_missing_and_wrong_type_inputs() {
        let directory = workspace();
        let missing = directory.path().join("missing.pdf");
        assert!(validate_conversion_paths(&missing, None)
            .expect_err("missing input should fail")
            .contains("does not exist"));

        let wrong_extension = create_input(directory.path(), "book.txt");
        assert!(validate_conversion_paths(&wrong_extension, None)
            .expect_err("wrong input extension should fail")
            .contains(".pdf or .cbz"));

        let folder = directory.path().join("folder.pdf");
        fs::create_dir(&folder).expect("folder fixture should be created");
        assert!(validate_conversion_paths(&folder, None)
            .expect_err("directory input should fail")
            .contains("not a regular file"));
    }
}

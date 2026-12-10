use std::path::Path;
use teff_provider::Part;

// The standalone branch has the legacy codec; integration adds the library-folder argument.
// Dispatch by the checked function signature so the same gate passes the folder at integration.
pub(super) trait Decoder<Args> {
    fn decode(&self, text: &str, folder: &Path) -> Result<Vec<Part>, String>;
}
impl<F> Decoder<()> for F
where
    F: Fn(&str) -> Result<Vec<Part>, String>,
{
    fn decode(&self, text: &str, _folder: &Path) -> Result<Vec<Part>, String> {
        self(text)
    }
}
impl<F> Decoder<((),)> for F
where
    F: Fn(&str, &Path) -> Result<Vec<Part>, String>,
{
    fn decode(&self, text: &str, folder: &Path) -> Result<Vec<Part>, String> {
        self(text, folder)
    }
}
pub(super) fn from_blocks<Args>(
    decode: impl Decoder<Args>,
    text: &str,
    folder: &Path,
) -> Result<Vec<Part>, String> {
    decode.decode(text, folder)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_checked_codec_signatures_work_and_the_folder_is_forwarded() {
        let folder = Path::new("library/project");
        let legacy = |text: &str| Ok(vec![Part::Text(text.into())]);
        assert!(
            matches!(&from_blocks(legacy,"legacy",folder).unwrap()[0],Part::Text(text) if text=="legacy")
        );
        let current = |text: &str, actual: &Path| {
            assert_eq!(actual, folder);
            Ok(vec![Part::Text(text.into())])
        };
        assert!(
            matches!(&from_blocks(current,"current",folder).unwrap()[0],Part::Text(text) if text=="current")
        );
    }
}

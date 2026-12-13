//! Chapter-save popup resources differ by installation. Select the complete
//! set together so the art, chip sheet and hit map cannot come from two titles.

const STEMS: [&str; 2] = [
    "System/SaveLoad/Popup/POP_SAVE_FEEL",
    "System/SaveLoad/POP_SAVE_FEEL",
];

pub fn stem(exists: impl Fn(&str) -> bool) -> Option<&'static str> {
    STEMS.into_iter().find(|stem| {
        [".png", "_CHIP.png", ".cmap"]
            .iter()
            .all(|suffix| exists(&format!("{stem}{suffix}")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_shiny_popup_subdirectory_and_hq_flat_directory() {
        for expected in STEMS {
            let files = [".png", "_CHIP.png", ".cmap"].map(|suffix| format!("{expected}{suffix}"));
            assert_eq!(stem(|path| files.iter().any(|p| p == path)), Some(expected));
        }
    }

    #[test]
    fn incomplete_or_mixed_asset_sets_are_rejected() {
        assert_eq!(stem(|_| false), None);
        assert_eq!(
            stem(|path| path == format!("{}.png", STEMS[0])
                || path == format!("{}_CHIP.png", STEMS[1])
                || path == format!("{}.cmap", STEMS[1])),
            None
        );
    }
}

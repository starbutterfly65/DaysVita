#![allow(dead_code)]
mod playback {
    pub mod text { include!(concat!(env!("OUT_DIR"), "/text.rs")); }
}
mod ui {
    pub mod screen {
        use days_ui::Image;
        pub struct Layer<'a>(pub &'a Image);
        pub struct Screen;
        pub struct WidgetState;
        impl Screen {
            pub fn compose(&self, _: &[WidgetState]) -> Image { Image::empty(1280,720) }
            pub fn draw(&self, _: &mut Image, _: &Layer<'_>) {}
            pub fn averaged<'a>(&self, b: &'a Image, _: (u32,u32,u32,u32), _: (f32,f32,f32,f32)) -> Layer<'a> { Layer(b) }
        }
    }
    pub mod backlog { include!(concat!(env!("OUT_DIR"), "/backlog.rs")); }
}
#[cfg(test)]
mod regressions {
    use super::*;
    fn font() -> days_font::Font {
        days_font::Font::parse_static(include_bytes!("../../../assets/daysengine-font.dat")).unwrap()
    }
    #[test]
    fn fullwidth_credits_and_symbols_have_visible_glyphs() {
        let f = font();
        assert_eq!(f.glyph_count(), 18797);
        for c in "ＳｃｈｏｏｌＤａｙｓＡｍａＦ２─—～！？あア漢化組".chars() {
            let g = f.glyph(c).unwrap().unwrap_or_else(|| panic!("missing {c} U+{:04X}",c as u32));
            assert!(g.luminance.iter().any(|&p| p>128), "no bright core for {c}");
        }
        for cp in 0x21u32..=0x7e {
            assert!(f.glyph(char::from_u32(cp).unwrap()).unwrap().unwrap().ink_bounds().is_some());
            assert!(f.glyph(char::from_u32(cp+0xfee0).unwrap()).unwrap().unwrap().ink_bounds().is_some());
        }
    }
    #[test]
    fn backlog_pixels_stay_in_body_at_different_scroll_positions() {
        let f=font();
        let entries: Vec<_>=(0..12).map(|_| ui::backlog::Entry{ speaker:"誠".into(), text:"感謝：ＳｃｈｏｏｌＤａｙｓ漢化組　程序：ＡｍａＦ翻譯：漢化組、昔神香　修圖：雪".into() }).collect();
        for at in [0, 5, 11] {
            let img=ui::backlog::draw(&f,&entries,at,ui::backlog::Flow::Vertical,false);
            let mut ink=0;
            for y in 0..img.height as usize {
                for x in 0..img.width as usize {
                    if img.rgba[(y*img.width as usize+x)*4+3] != 0 {
                        assert!((96..650).contains(&y), "ink outside body: {x},{y}");
                        assert!(x<1280);
                        ink+=1;
                    }
                }
            }
            assert!(ink>1000, "clipping must not just erase the backlog");
            if at == 11 { std::fs::write("../../target/backlog-preview.rgba", &img.rgba).unwrap(); }
        }
    }
}

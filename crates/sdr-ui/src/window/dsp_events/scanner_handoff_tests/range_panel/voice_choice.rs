//! A Range Search never writes the voice squelch selector.
use super::*;

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn a_selected_voice_squelch_stays_when_its_edit_ends_a_range_search() {
    const SYLLABIC_INDEX: u32 = 1;
    const SNR_INDEX: u32 = 2;
    for index in [SYLLABIC_INDEX, SNR_INDEX] {
        let rig = Rig::new(&json!({}));
        rig.ready("150.05");
        let req = rig.start();
        window(&req, visit(&req));
        tick(rig.panel());
        let selector = &rig.ctx.radio_panel.voice_squelch_row;
        selector.set_selected(index);
        // The engine ends the search on this edit.
        req.emit_for_test(visit(&req), Event::Stopped).unwrap();
        rig.until(|| rig.panel().mode_row.is_sensitive());
        assert_eq!(selector.selected(), index);
        handle_dsp_message(stopped(), &rig.ctx);
        assert_eq!(selector.selected(), index);
    }
}

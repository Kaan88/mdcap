use super::*;

#[test]
fn keys_match_the_design_table() {
    let expected = [
        ('A', false, Tool::Arrow),
        ('A', true, Tool::Line),
        ('r', false, Tool::Rectangle),
        ('E', false, Tool::Ellipse),
        ('D', false, Tool::Pen),
        ('H', false, Tool::Highlighter),
        ('T', false, Tool::Text),
        ('N', false, Tool::Step),
        ('B', false, Tool::Callout),
        ('X', false, Tool::Redact),
        ('G', false, Tool::Spotlight),
        ('M', false, Tool::Magnifier),
        ('U', false, Tool::Measure),
        ('I', false, Tool::Picker),
        ('K', false, Tool::Crop),
    ];
    for (ch, shift, tool) in expected {
        assert_eq!(Tool::from_key(ch, shift), Some(tool), "{ch} {shift}");
    }
    assert_eq!(Tool::from_key('Q', false), None);
    assert_eq!(Tool::from_key('R', true), None);
    let mut keys: Vec<_> = Tool::ALL.iter().map(|t| t.key()).collect();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), Tool::ALL.len(), "every tool has its own key");
    assert!(!Tool::Crop.on_overlay());
    assert!(!Tool::Picker.draws());
}

#[test]
fn recent_colours_keep_five_newest_first_without_repeats() {
    let mut r = Recent::default();
    for c in FIXED {
        r.push(c);
    }
    r.push(FIXED[5].with_alpha(10));
    assert_eq!(r.colours().len(), RECENT);
    assert_eq!(r.colours()[0], FIXED[5]);
    assert_eq!(r.colours()[1], FIXED[7]);
    assert_eq!(Recent::parse(&r.to_text()), r);
    assert_eq!(Recent::parse("#zz #ffffff  junk").colours(), &[FIXED[7]]);
}

#[test]
fn options_round_trip_and_bad_lines_keep_defaults() {
    let mut o = Options::default();
    o.arrow.width = 7.5;
    o.arrow.head = crate::annotate::object::Head::Open;
    o.rectangle.fill = Some(Colour::rgb(0x112233).with_alpha(50));
    o.ellipse.outline = None;
    o.text.plate = Plate::Back(Colour::rgb(0));
    o.redact.style = Redaction::Pixelate;
    o.measure.area = true;
    assert_eq!(Options::parse(&o.to_text()), o);
    let bad = "arrow.width=-3\narrow.colour=red\nnonsense\nredact.strength=0\nzzz.width=3\n\
               rectangle.dash=wavy\nspotlight.dim=900\ntext.plate=back:#12";
    assert_eq!(Options::parse(bad), Options::default());
}

#[test]
fn setting_a_colour_follows_each_tool() {
    let mut o = Options::default();
    let blue = Colour::rgb(0x0000ff);
    for tool in Tool::ALL {
        o.set_colour(tool, blue);
        if let Some(c) = o.colour(tool) {
            assert_eq!(c.with_alpha(255), blue, "{tool:?}");
        }
    }
    o.rectangle.outline = None;
    o.rectangle.fill = Some(Colour::rgb(0).with_alpha(40));
    o.set_colour(Tool::Rectangle, Colour::rgb(0xff0000));
    assert_eq!(o.rectangle.fill, Some(Colour::rgb(0xff0000).with_alpha(40)));
    o.rectangle.fill = None;
    o.set_colour(Tool::Rectangle, blue);
    assert_eq!(o.rectangle.outline, Some(blue));
}

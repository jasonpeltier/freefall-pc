//! Guide-mode drawing layer and companion cursor model (`x-draw` in
//! `protocol/freefall-protocol.v1.json`, mirror of `src/freefall/draw.py` and
//! `app/Sources/FreefallCore/Draw.swift`).
//!
//! Drawings never post input. They run in every mode (Dry-run, Background,
//! Drive, and Guide) and acknowledge with `observed.via = "overlay"`.

use crate::plan::Mapping;

pub const MAX_LABEL: usize = 120;
pub const MAX_TEXT: usize = 120;
pub const MAX_CARD: usize = 600;
pub const MAX_ANSWER: usize = 4_000;
pub const MAX_STROKE_POINTS: usize = 48;
pub const MAX_INK_MOVES: usize = 64;
pub const MAX_STEP: i64 = 99;
pub const MAX_WIDTH: i64 = 24;
pub const MIN_SPEED: i64 = 50;
pub const MAX_SPEED: i64 = 4_000;
pub const MAX_ON_SCREEN: usize = 24;
pub const MAX_KEPT: usize = 8;
pub const DEFAULT_LIFE_S: f64 = 6.0;
pub const FADE_S: f64 = 0.5;
pub const MIN_ALPHA: u8 = 0x40;

const REFUSED_ICONS: &[&str] = &["apple.logo", "applelogo"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawShape {
    Box,
    Highlight,
    Circle,
    Ellipse,
    Line,
    Arrow,
    Stroke,
    Step,
    Label,
    Card,
    Text,
    Pen,
    Marker,
    Erase,
    Answer,
}

impl DrawShape {
    pub fn parse_verb(v: &str) -> Option<Self> {
        let canonical = match v {
            "rect" | "rectangle" => "box",
            "oval" => "ellipse",
            "polyline" => "stroke",
            "highlighter" => "marker",
            "badge" => "step",
            "eraser" => "erase",
            "callout" => "card",
            other => other,
        };
        Some(match canonical {
            "box" => Self::Box,
            "highlight" => Self::Highlight,
            "circle" => Self::Circle,
            "ellipse" => Self::Ellipse,
            "line" => Self::Line,
            "arrow" => Self::Arrow,
            "stroke" => Self::Stroke,
            "step" => Self::Step,
            "label" => Self::Label,
            "card" => Self::Card,
            "text" => Self::Text,
            "pen" => Self::Pen,
            "marker" => Self::Marker,
            "erase" => Self::Erase,
            "answer" => Self::Answer,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Box => "box",
            Self::Highlight => "highlight",
            Self::Circle => "circle",
            Self::Ellipse => "ellipse",
            Self::Line => "line",
            Self::Arrow => "arrow",
            Self::Stroke => "stroke",
            Self::Step => "step",
            Self::Label => "label",
            Self::Card => "card",
            Self::Text => "text",
            Self::Pen => "pen",
            Self::Marker => "marker",
            Self::Erase => "erase",
            Self::Answer => "answer",
        }
    }

    pub fn takes_element(self) -> bool {
        matches!(
            self,
            Self::Box
                | Self::Highlight
                | Self::Circle
                | Self::Ellipse
                | Self::Arrow
                | Self::Step
                | Self::Label
                | Self::Card
                | Self::Answer
        )
    }

    pub fn takes_label(self) -> bool {
        matches!(
            self,
            Self::Box | Self::Highlight | Self::Circle | Self::Ellipse | Self::Arrow | Self::Step
        )
    }

    pub fn needs_text(self) -> bool {
        matches!(self, Self::Label | Self::Card | Self::Text | Self::Answer)
    }

    pub fn takes_width(self) -> bool {
        matches!(
            self,
            Self::Line
                | Self::Arrow
                | Self::Stroke
                | Self::Pen
                | Self::Marker
                | Self::Box
                | Self::Highlight
                | Self::Circle
                | Self::Ellipse
        )
    }

    pub fn takes_icon(self) -> bool {
        matches!(self, Self::Label | Self::Card | Self::Step | Self::Answer)
    }

    pub fn paced(self) -> bool {
        matches!(self, Self::Stroke | Self::Pen | Self::Marker)
    }
}

/// RGBA color in 0..=255.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const CORAL: Self = Self {
        r: 0xff,
        g: 0x5a,
        b: 0x36,
        a: 0xff,
    };

    pub fn from_name(name: &str) -> Option<Self> {
        let (r, g, b) = match name {
            "red" => (0xff, 0x3b, 0x30),
            "orange" => (0xff, 0x6b, 0x35),
            "yellow" => (0xff, 0xcc, 0x00),
            "green" => (0x34, 0xc7, 0x59),
            "mint" => (0x00, 0xc7, 0xbe),
            "teal" => (0x30, 0xb0, 0xc7),
            "cyan" => (0x32, 0xad, 0xe6),
            "blue" => (0x00, 0x7a, 0xff),
            "indigo" => (0x58, 0x56, 0xd6),
            "purple" => (0xaf, 0x52, 0xde),
            "pink" => (0xff, 0x2d, 0x55),
            "brown" => (0xa2, 0x84, 0x5e),
            "gray" => (0x8e, 0x8e, 0x93),
            "white" => (0xff, 0xff, 0xff),
            "black" => (0x1c, 0x1c, 0x1e),
            _ => return None,
        };
        Some(Self { r, g, b, a: 0xff })
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        let low = raw.to_ascii_lowercase();
        if let Some(c) = Self::from_name(&low) {
            return Ok(c);
        }
        if let Some(hex) = low.strip_prefix('#')
            && (hex.len() == 6 || hex.len() == 8)
            && hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            let r = u8::from_str_radix(&hex[0..2], 16).map_err(|_| "bad color")?;
            let g = u8::from_str_radix(&hex[2..4], 16).map_err(|_| "bad color")?;
            let b = u8::from_str_radix(&hex[4..6], 16).map_err(|_| "bad color")?;
            let a = if hex.len() == 8 {
                let alpha = u8::from_str_radix(&hex[6..8], 16).map_err(|_| "bad color")?;
                if alpha < MIN_ALPHA {
                    return Err(format!(
                        "color '{raw}' is nearly invisible: alpha at least {MIN_ALPHA:02x}"
                    ));
                }
                alpha
            } else {
                0xff
            };
            return Ok(Self { r, g, b, a });
        }
        Err(format!("unknown color '{raw}'"))
    }
}

/// Parsed draw line before frame-to-screen mapping.
#[derive(Debug, Clone, PartialEq)]
pub enum DrawCommand {
    Clear,
    Spec(DrawSpec),
}

#[derive(Debug, Clone, PartialEq)]
pub struct DrawSpec {
    pub shape: DrawShape,
    /// Frame pixels as written (empty for `#N` or unanchored `answer "..."`).
    pub nums: Vec<i64>,
    pub element: Option<u32>,
    pub step: Option<i64>,
    pub text: Option<String>,
    pub id: Option<String>,
    pub color: Rgba,
    pub keep: bool,
    pub icon: Option<String>,
    pub width: Option<i64>,
    pub speed: Option<i64>,
    pub straight: bool,
}

impl Default for DrawSpec {
    fn default() -> Self {
        Self {
            shape: DrawShape::Box,
            nums: Vec::new(),
            element: None,
            step: None,
            text: None,
            id: None,
            color: Rgba::CORAL,
            keep: false,
            icon: None,
            width: None,
            speed: None,
            straight: false,
        }
    }
}

/// True when `verb` is a draw verb or alias (including `clear`).
pub fn is_draw_verb(verb: &str) -> bool {
    verb == "clear" || DrawShape::parse_verb(verb).is_some()
}

/// Parse one draw command line (`box ...`, `arrow ...`, `clear`, `answer "..."`, etc.).
pub fn parse_draw(raw: &str) -> Result<DrawCommand, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty draw line".into());
    }
    let (verb_raw, rest) = trimmed
        .split_once(char::is_whitespace)
        .map_or((trimmed, ""), |(v, r)| (v, r.trim()));
    let verb = verb_raw.to_ascii_lowercase();
    if verb == "clear" {
        if !rest.is_empty() {
            return Err("clear takes no arguments".into());
        }
        return Ok(DrawCommand::Clear);
    }
    let shape = DrawShape::parse_verb(&verb).ok_or_else(|| format!("unknown draw verb '{verb}'"))?;
    let toks = tokenize(rest)?;

    let mut spec = DrawSpec {
        shape,
        color: default_color_for(shape),
        ..Default::default()
    };

    let mut i = 0;

    // `step K ...` starts with the step number K (1..=99).
    if shape == DrawShape::Step {
        let k = toks
            .get(i)
            .and_then(|t| parse_int(t).ok())
            .ok_or("step needs K X Y or K #N")?;
        if !(1..=MAX_STEP).contains(&k) {
            return Err(format!("step K must be 1-{MAX_STEP}"));
        }
        spec.step = Some(k);
        i += 1;
    }

    // `erase @id | erase X Y W H`
    if shape == DrawShape::Erase {
        if let Some(first) = toks.get(i)
            && (first.starts_with('@') || first.to_ascii_lowercase().starts_with("id="))
        {
            parse_options(&mut spec, &toks[i..])?;
            if spec.id.is_none() {
                return Err("erase needs @id or X Y W H".into());
            }
            return Ok(DrawCommand::Spec(spec));
        }
        let nums = take_ints(&toks, &mut i, Some(4))?;
        if nums.len() != 4 || nums[2] <= 0 || nums[3] <= 0 {
            return Err("erase needs @id or X Y W H".into());
        }
        spec.nums = nums;
        parse_options(&mut spec, &toks[i..])?;
        return Ok(DrawCommand::Spec(spec));
    }

    // Geometry: either `#N`, coordinates, or omitted (for `answer "..."`).
    if shape.takes_element()
        && let Some(tok) = toks.get(i)
        && let Some(el) = parse_element_ref(tok)
    {
        spec.element = Some(el);
        i += 1;
    } else {
        match shape {
            DrawShape::Box | DrawShape::Highlight | DrawShape::Ellipse => {
                let nums = take_ints(&toks, &mut i, Some(4))?;
                if nums.len() != 4 || nums[2] <= 0 || nums[3] <= 0 {
                    return Err(format!("{} needs X Y W H or #N", shape.as_str()));
                }
                spec.nums = nums;
            }
            DrawShape::Circle => {
                let nums = take_ints(&toks, &mut i, Some(3))?;
                if nums.len() != 3 || nums[2] <= 0 {
                    return Err("circle needs X Y R or #N".into());
                }
                spec.nums = nums;
            }
            DrawShape::Line | DrawShape::Arrow => {
                let nums = take_ints(&toks, &mut i, Some(4))?;
                if nums.len() != 4 {
                    return Err(format!("{} needs X1 Y1 X2 Y2", shape.as_str()));
                }
                spec.nums = nums;
            }
            DrawShape::Stroke => {
                let nums = take_ints(&toks, &mut i, None)?;
                if nums.len() < 4 || nums.len() % 2 != 0 || nums.len() / 2 > MAX_STROKE_POINTS {
                    return Err(format!("stroke needs 2-{MAX_STROKE_POINTS} points: X1 Y1 X2 Y2 ..."));
                }
                spec.nums = nums;
            }
            DrawShape::Pen | DrawShape::Marker => {
                let nums = take_ints(&toks, &mut i, None)?;
                if nums.len() < 4 || nums.len() % 2 != 0 || (nums.len() - 2) / 2 > MAX_INK_MOVES {
                    return Err(format!(
                        "{} needs X Y then 1-{MAX_INK_MOVES} relative moves DX DY",
                        shape.as_str()
                    ));
                }
                spec.nums = nums;
            }
            DrawShape::Step | DrawShape::Label | DrawShape::Card | DrawShape::Text => {
                let nums = take_ints(&toks, &mut i, Some(2))?;
                if nums.len() != 2 {
                    return Err(format!("{} needs X Y", shape.as_str()));
                }
                spec.nums = nums;
            }
            DrawShape::Answer => {
                // `answer "text"` OR `answer X Y "text"`
                if toks.get(i).is_some_and(|t| parse_int(t).is_ok()) {
                    let nums = take_ints(&toks, &mut i, Some(2))?;
                    if nums.len() != 2 {
                        return Err("answer needs \"text\", #N \"text\", or X Y \"text\"".into());
                    }
                    spec.nums = nums;
                }
            }
            DrawShape::Erase => unreachable!(),
        }
    }

    // Quoted text (required for label/card/text/answer, optional for box/circle/ellipse/arrow/step).
    if let Some(tok) = toks.get(i)
        && is_quoted(tok)
    {
        if !shape.needs_text() && !shape.takes_label() {
            return Err(format!("{} does not take text", shape.as_str()));
        }
        spec.text = Some(validate_text(tok, shape)?);
        i += 1;
    } else if shape.needs_text() {
        return Err(format!("{} needs quoted text", shape.as_str()));
    }

    parse_options(&mut spec, &toks[i..])?;
    Ok(DrawCommand::Spec(spec))
}

fn default_color_for(shape: DrawShape) -> Rgba {
    match shape {
        DrawShape::Marker => Rgba {
            r: 0xff,
            g: 0xcc,
            b: 0x00,
            a: 0x88,
        },
        _ => Rgba::CORAL,
    }
}

fn tokenize(rest: &str) -> Result<Vec<String>, String> {
    let bytes = rest.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b',' | b'\n' | b'\r') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            let start = i;
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    closed = true;
                    i += 1;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err("unclosed quote in draw line".into());
            }
            out.push(rest[start..i].to_string());
        } else {
            let start = i;
            while i < bytes.len() && !matches!(bytes[i], b' ' | b'\t' | b',' | b'\n' | b'\r' | b'"' | b'\'') {
                i += 1;
            }
            out.push(rest[start..i].to_string());
        }
    }
    Ok(out)
}

fn is_quoted(tok: &str) -> bool {
    tok.len() >= 2 && ((tok.starts_with('"') && tok.ends_with('"')) || (tok.starts_with('\'') && tok.ends_with('\'')))
}

fn unquote(raw: &str) -> String {
    let inner = if is_quoted(raw) { &raw[1..raw.len() - 1] } else { raw };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('\'') => out.push('\''),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_int(tok: &str) -> Result<i64, String> {
    let unsigned = tok.strip_prefix('-').unwrap_or(tok);
    let (whole, part) = unsigned.split_once('.').unwrap_or((unsigned, "0"));
    if [whole, part]
        .iter()
        .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err("not a number".into());
    }
    let v: f64 = tok.parse().map_err(|_| "not a number")?;
    if !(i32::MIN as f64..=i32::MAX as f64).contains(&v) {
        return Err("number out of range".into());
    }
    Ok(v.round_ties_even() as i64)
}

fn take_ints(toks: &[String], i: &mut usize, max: Option<usize>) -> Result<Vec<i64>, String> {
    let mut nums = Vec::new();
    while *i < toks.len() {
        if max.is_some_and(|m| nums.len() >= m) {
            break;
        }
        match parse_int(&toks[*i]) {
            Ok(n) => {
                nums.push(n);
                *i += 1;
            }
            Err(_) => break,
        }
    }
    Ok(nums)
}

fn parse_element_ref(tok: &str) -> Option<u32> {
    let digits = tok.strip_prefix('#')?;
    if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u32 = digits.parse().ok()?;
    (1..=100_000).contains(&n).then_some(n)
}

fn validate_text(raw: &str, shape: DrawShape) -> Result<String, String> {
    let text = unquote(raw);
    if matches!(shape, DrawShape::Card | DrawShape::Answer) {
        let limit = if shape == DrawShape::Card { MAX_CARD } else { MAX_ANSWER };
        let s = text.trim();
        if s.is_empty() {
            return Err(format!("{} needs text", shape.as_str()));
        }
        if s.chars().count() > limit {
            return Err(format!("{} text longer than {limit} chars", shape.as_str()));
        }
        if s.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
            return Err(format!("{} text has control characters", shape.as_str()));
        }
        let plain = strip_links(s);
        if asks_for_secret(&plain) {
            return Err(format!(
                "{} text asks for a password or code: Freefall never asks for one on screen",
                shape.as_str()
            ));
        }
        return Ok(plain);
    }

    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let limit = if shape == DrawShape::Text { MAX_TEXT } else { MAX_LABEL };
    if shape.needs_text() && collapsed.is_empty() {
        return Err(format!("{} needs text", shape.as_str()));
    }
    if collapsed.chars().count() > limit || collapsed.chars().any(char::is_control) {
        return Err(format!(
            "{} text must be 1-{limit} printable chars on one line",
            shape.as_str()
        ));
    }
    if asks_for_secret(&collapsed) {
        return Err(format!(
            "{} text asks for a password or code: Freefall never asks for one on screen",
            shape.as_str()
        ));
    }
    Ok(collapsed)
}

/// Strip markdown `[text](url)` and `<scheme:url>` links so nothing on the
/// overlay behaves or looks like a clickable link.
pub fn strip_links(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        // `[label](url)` -> `label`
        if chars[i] == '['
            && let Some(close_br) = (i + 1..chars.len()).find(|&j| chars[j] == ']' || chars[j] == '\n')
            && chars[close_br] == ']'
            && close_br + 1 < chars.len()
            && chars[close_br + 1] == '('
            && let Some(close_par) = (close_br + 2..chars.len()).find(|&j| chars[j] == ')' || chars[j] == '\n')
            && chars[close_par] == ')'
        {
            for &c in &chars[i + 1..close_br] {
                out.push(c);
            }
            i = close_par + 1;
            continue;
        }
        // `<http://...>` -> `http://...`
        if chars[i] == '<'
            && let Some(close_gt) = (i + 1..chars.len()).find(|&j| chars[j] == '>' || chars[j].is_whitespace())
            && chars[close_gt] == '>'
        {
            let inner: String = chars[i + 1..close_gt].iter().collect();
            if let Some((scheme, _)) = inner.split_once(':')
                && !scheme.is_empty()
                && scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
            {
                out.push_str(&inner);
                i = close_gt + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Mirror of `draw.asks_for_secret`: reject overlay text asking the user for a
/// password, passcode, PIN, or verification/2FA code.
pub fn asks_for_secret(text: &str) -> bool {
    const PROMPT_WORDS: &[&str] = &[
        "enter", "type", "give", "send", "share", "tell", "provide", "paste", "input", "write", "reenter", "re-enter",
        "confirm", "submit", "say", "read out", "what's", "what is",
    ];
    const SECRET_WORDS: &[&str] = &[
        "password",
        "passcode",
        "passphrase",
        "pin",
        "verification code",
        "security code",
        "one-time code",
        "one time code",
        "2fa code",
        "login code",
        "sms code",
        "authentication code",
    ];

    let low = text.to_ascii_lowercase();
    for line in low.split(['.', '\n']) {
        for &prompt in PROMPT_WORDS {
            let mut search_from = 0;
            while let Some(rel) = line[search_from..].find(prompt) {
                let start = search_from + rel;
                let end = start + prompt.len();
                let left_ok = start == 0 || !line.as_bytes()[start - 1].is_ascii_alphanumeric();
                let right_ok = end == line.len() || !line.as_bytes()[end].is_ascii_alphanumeric();
                if left_ok && right_ok {
                    let window_end = line
                        .char_indices()
                        .skip_while(|&(idx, _)| idx < end)
                        .nth(48)
                        .map_or(line.len(), |(idx, _)| idx);
                    let window = &line[end..window_end];
                    for &secret in SECRET_WORDS {
                        if let Some(s_pos) = window.find(secret) {
                            let s_end = s_pos + secret.len();
                            let s_left = s_pos == 0 || !window.as_bytes()[s_pos - 1].is_ascii_alphanumeric();
                            let s_right = s_end == window.len()
                                || !window.as_bytes()[s_end].is_ascii_alphanumeric()
                                || (window.as_bytes()[s_end] == b's'
                                    && (s_end + 1 == window.len()
                                        || !window.as_bytes()[s_end + 1].is_ascii_alphanumeric()));
                            if s_left && s_right && s_pos <= 32 {
                                return true;
                            }
                        }
                    }
                }
                search_from = end;
            }
        }
    }
    false
}

fn parse_options(spec: &mut DrawSpec, opts: &[String]) -> Result<(), String> {
    let verb = spec.shape.as_str();
    for raw in opts {
        let (key_raw, val_opt) = match raw.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (raw.as_str(), None),
        };
        let key = key_raw.to_ascii_lowercase();
        if raw.starts_with('@') || (key == "id" && val_opt.is_some()) {
            let name = raw.strip_prefix('@').or(val_opt).unwrap_or("");
            if name.is_empty()
                || name.len() > 24
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Err(format!("bad id '{raw}': 1-24 letters, digits, - or _"));
            }
            spec.id = Some(name.to_string());
        } else if key == "keep" && val_opt.is_none() {
            spec.keep = true;
        } else if key == "straight" && val_opt.is_none() && spec.shape == DrawShape::Arrow {
            spec.straight = true;
        } else if ((key == "color" || key == "colour") && val_opt.is_some())
            || (val_opt.is_none() && Rgba::from_name(&key).is_some())
        {
            let c_str = val_opt.unwrap_or(&key);
            spec.color = Rgba::parse(c_str)?;
        } else if key == "icon"
            && let Some(icon) = val_opt
            && spec.shape.takes_icon()
        {
            if icon.is_empty()
                || icon.len() > 48
                || !icon
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.')
            {
                return Err(format!("bad icon '{icon}'"));
            }
            if REFUSED_ICONS.contains(&icon) {
                return Err(format!(
                    "icon '{icon}' is not allowed: a drawing never wears the system's marks"
                ));
            }
            spec.icon = Some(icon.to_string());
        } else if key == "width"
            && let Some(raw_w) = val_opt
            && spec.shape.takes_width()
        {
            let w = parse_int(raw_w)?;
            if !(1..=MAX_WIDTH).contains(&w) {
                return Err(format!("width must be 1-{MAX_WIDTH}"));
            }
            spec.width = Some(w);
        } else if key == "speed"
            && let Some(raw_s) = val_opt
            && spec.shape.paced()
        {
            let v = raw_s.to_ascii_lowercase();
            let s = match v.as_str() {
                "slow" => 300,
                "normal" => 700,
                "fast" => 1_600,
                _ => parse_int(&v)?,
            };
            if !(MIN_SPEED..=MAX_SPEED).contains(&s) {
                return Err(format!("speed must be slow, normal, fast or {MIN_SPEED}-{MAX_SPEED}"));
            }
            spec.speed = Some(s);
        } else {
            return Err(format!("unknown {verb} option '{raw}'"));
        }
    }
    Ok(())
}

/// Geometry resolved into global screen coordinates (virtual-desktop pixels).
#[derive(Debug, Clone, PartialEq)]
pub enum ScreenGeometry {
    Rect([f64; 4]),
    Circle {
        cx: f64,
        cy: f64,
        r: f64,
    },
    Line {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    },
    Polyline(Vec<[f64; 2]>),
    Point([f64; 2]),
    /// Unanchored answer card placed neatly near the top-right of the active display.
    FloatingCard([f64; 4]),
}

impl ScreenGeometry {
    /// Axis-aligned bounding box `[x, y, w, h]` in screen coordinates.
    pub fn bounds(&self) -> [f64; 4] {
        match self {
            Self::Rect(r) | Self::FloatingCard(r) => *r,
            Self::Circle { cx, cy, r } => [cx - r, cy - r, r * 2.0, r * 2.0],
            Self::Line { x1, y1, x2, y2 } => {
                let min_x = x1.min(*x2);
                let min_y = y1.min(*y2);
                [min_x, min_y, (x1 - x2).abs().max(4.0), (y1 - y2).abs().max(4.0)]
            }
            Self::Polyline(pts) => {
                if pts.is_empty() {
                    return [0.0; 4];
                }
                let mut min_x = pts[0][0];
                let mut min_y = pts[0][1];
                let mut max_x = min_x;
                let mut max_y = min_y;
                for p in pts {
                    min_x = min_x.min(p[0]);
                    min_y = min_y.min(p[1]);
                    max_x = max_x.max(p[0]);
                    max_y = max_y.max(p[1]);
                }
                [min_x, min_y, (max_x - min_x).max(4.0), (max_y - min_y).max(4.0)]
            }
            Self::Point([x, y]) => [x - 16.0, y - 16.0, 32.0, 32.0],
        }
    }
    /// Translate geometry in-place by `(dx, dy)` screen pixels (window tracking).
    pub fn shift(&mut self, dx: f64, dy: f64) {
        match self {
            Self::Rect(r) | Self::FloatingCard(r) => {
                r[0] += dx;
                r[1] += dy;
            }
            Self::Circle { cx, cy, .. } => {
                *cx += dx;
                *cy += dy;
            }
            Self::Line { x1, y1, x2, y2 } => {
                *x1 += dx;
                *y1 += dy;
                *x2 += dx;
                *y2 += dy;
            }
            Self::Polyline(pts) => {
                for p in pts {
                    p[0] += dx;
                    p[1] += dy;
                }
            }
            Self::Point([x, y]) => {
                *x += dx;
                *y += dy;
            }
        }
    }

    /// Anchor point used to attach a drawing to the underlying window.
    pub fn anchor_point(&self) -> [f64; 2] {
        let b = self.bounds();
        [b[0] + b[2] * 0.5, b[1] + b[3] * 0.5]
    }
}

pub fn rects_intersect(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[0] + b[2] && a[0] + a[2] > b[0] && a[1] < b[1] + b[3] && a[1] + a[3] > b[1]
}

pub fn point_in_rect(px: f64, py: f64, r: [f64; 4]) -> bool {
    px >= r[0] && px <= r[0] + r[2] && py >= r[1] && py <= r[1] + r[3]
}

pub fn dist_to_segment(px: f64, py: f64, x1: f64, y1: f64, x2: f64, y2: f64) -> f64 {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-6 {
        return (px - x1).hypot(py - y1);
    }
    let t = (((px - x1) * dx + (py - y1) * dy) / len_sq).clamp(0.0, 1.0);
    (px - (x1 + t * dx)).hypot(py - (y1 + t * dy))
}

/// Resolved screen rect `[x, y, w, h]` for a `Card` or `Answer` item clamped into `viewport` `[vx, vy, vw, vh]`.
pub fn card_layout_rect(item: &DrawItem, viewport: [f64; 4]) -> Option<[f64; 4]> {
    if !matches!(item.shape, DrawShape::Card | DrawShape::Answer) {
        return None;
    }
    let text = item.text.as_deref().unwrap_or("");
    let base = match item.geometry {
        ScreenGeometry::FloatingCard(r) => r,
        ScreenGeometry::Point([px, py]) => [px + 12.0, py + 12.0, 340.0, 140.0],
        _ => item.geometry.bounds(),
    };
    let w = base[2].clamp(220.0, 440.0);
    let lines = text.lines().map(|l| (l.chars().count() / 46) + 1).sum::<usize>().max(1);
    let h = ((lines as f64) * 20.0 + 36.0).clamp(72.0, 380.0);
    let x = base[0].clamp(
        viewport[0] + 12.0,
        (viewport[0] + viewport[2] - w - 12.0).max(viewport[0] + 12.0),
    );
    let y = base[1].clamp(
        viewport[1] + 12.0,
        (viewport[1] + viewport[3] - h - 12.0).max(viewport[1] + 12.0),
    );
    Some([x, y, w, h])
}

/// Hover `×` close-button rect `[x, y, w, h]` in screen coordinates for any drawing.
pub fn close_button_rect(item: &DrawItem, viewport: [f64; 4]) -> [f64; 4] {
    let size = 22.0;
    if let Some(card) = card_layout_rect(item, viewport) {
        return [card[0] + card[2] - size - 8.0, card[1] + 8.0, size, size];
    }
    let b = item.geometry.bounds();
    let x = (b[0] + b[2] - size * 0.5).clamp(viewport[0] + 4.0, viewport[0] + viewport[2] - size - 4.0);
    let y = (b[1] - size * 0.5).clamp(viewport[1] + 4.0, viewport[1] + viewport[3] - size - 4.0);
    [x, y, size, size]
}

/// Hover `Copy` button rect `[x, y, w, h]` in screen coordinates (only for `Card` / `Answer`).
pub fn copy_button_rect(item: &DrawItem, viewport: [f64; 4]) -> Option<[f64; 4]> {
    let card = card_layout_rect(item, viewport)?;
    let w = 52.0;
    let h = 22.0;
    Some([card[0] + card[2] - 22.0 - 8.0 - 6.0 - w, card[1] + 8.0, w, h])
}

/// True when screen point `(px, py)` hovers a drawing.
///
/// Shapes (`Box`, `Highlight`, `Ellipse`, `Circle`, `Line`, `Arrow`, `Stroke`,
/// `Pen`, `Marker`) only match a 12 px band along their outline so the interior
/// stays 100% click-through for the app underneath.
pub fn hit_test_item(px: f64, py: f64, item: &DrawItem, viewport: [f64; 4]) -> bool {
    const BAND: f64 = 12.0;
    if let Some(card) = card_layout_rect(item, viewport) {
        return point_in_rect(px, py, card);
    }
    match (&item.shape, &item.geometry) {
        (DrawShape::Box | DrawShape::Highlight, ScreenGeometry::Rect(r)) => {
            let outer = [r[0] - BAND, r[1] - BAND, r[2] + BAND * 2.0, r[3] + BAND * 2.0];
            if !point_in_rect(px, py, outer) {
                return false;
            }
            if r[2] <= BAND * 2.0 || r[3] <= BAND * 2.0 {
                return true;
            }
            let inner = [r[0] + BAND, r[1] + BAND, r[2] - BAND * 2.0, r[3] - BAND * 2.0];
            !point_in_rect(px, py, inner)
        }
        (DrawShape::Ellipse, ScreenGeometry::Rect(r)) => {
            let rx = (r[2] * 0.5).max(1.0);
            let ry = (r[3] * 0.5).max(1.0);
            let cx = r[0] + rx;
            let cy = r[1] + ry;
            let dx = px - cx;
            let dy = py - cy;
            let outer = (dx / (rx + BAND)).powi(2) + (dy / (ry + BAND)).powi(2);
            if outer > 1.0 {
                return false;
            }
            if rx <= BAND || ry <= BAND {
                return true;
            }
            let inner = (dx / (rx - BAND)).powi(2) + (dy / (ry - BAND)).powi(2);
            inner >= 1.0
        }
        (DrawShape::Circle, ScreenGeometry::Circle { cx, cy, r }) => {
            let d = (px - cx).hypot(py - cy);
            (d - r).abs() <= BAND
        }
        (DrawShape::Line | DrawShape::Arrow, ScreenGeometry::Line { x1, y1, x2, y2 }) => {
            dist_to_segment(px, py, *x1, *y1, *x2, *y2) <= BAND
        }
        (DrawShape::Stroke | DrawShape::Pen | DrawShape::Marker, ScreenGeometry::Polyline(pts)) => {
            let tol = BAND.max(item.width * 0.65);
            pts.windows(2)
                .any(|seg| dist_to_segment(px, py, seg[0][0], seg[0][1], seg[1][0], seg[1][1]) <= tol)
        }
        _ => {
            let b = item.geometry.bounds();
            point_in_rect(px, py, [b[0] - 6.0, b[1] - 6.0, b[2] + 12.0, b[3] + 12.0])
        }
    }
}

/// Interactive confirmation prompt rendered beside the companion cursor.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfirmPill {
    pub confirm_id: String,
    pub summary: String,
    pub countdown_s: f64,
    pub started_at: f64,
}

/// Resolved screen rectangles of the clickable floating confirmation pill.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConfirmPillLayout {
    pub pill_rect: [f64; 4],
    pub approve_rect: [f64; 4],
    pub cancel_rect: [f64; 4],
}

pub fn confirm_pill_layout(companion_pos: [f64; 2], viewport: [f64; 4]) -> ConfirmPillLayout {
    let w = 310.0;
    let h = 76.0;
    let preferred_x = if companion_pos[0] + 24.0 + w > viewport[0] + viewport[2] - 12.0 {
        companion_pos[0] - 24.0 - w
    } else {
        companion_pos[0] + 24.0
    };
    let x = preferred_x.clamp(
        viewport[0] + 12.0,
        (viewport[0] + viewport[2] - w - 12.0).max(viewport[0] + 12.0),
    );
    let y = (companion_pos[1] - h * 0.5).clamp(
        viewport[1] + 12.0,
        (viewport[1] + viewport[3] - h - 12.0).max(viewport[1] + 12.0),
    );
    let btn_y = y + h - 32.0;
    let btn_h = 24.0;
    let approve_rect = [x + w - 92.0, btn_y, 80.0, btn_h];
    let cancel_rect = [x + w - 92.0 - 8.0 - 72.0, btn_y, 72.0, btn_h];
    ConfirmPillLayout {
        pill_rect: [x, y, w, h],
        approve_rect,
        cancel_rect,
    }
}

/// Always-on-top compact status HUD pill anchored at top-center of the screen
/// so the user always sees Listening / Paused / Working state over full-screen apps.
#[derive(Debug, Clone, PartialEq)]
pub struct HudPill {
    pub title: String,
    pub subtitle: String,
    pub paused: bool,
    pub live: bool,
    pub mic_level: f32,
}

/// Resolved screen rectangles of the clickable top-center status HUD pill.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HudPillLayout {
    pub pill_rect: [f64; 4],
    pub mute_rect: Option<[f64; 4]>,
    pub stop_rect: [f64; 4],
}

pub fn hud_pill_layout(viewport: [f64; 4], show_mute: bool) -> HudPillLayout {
    let w = (if show_mute { 416.0_f64 } else { 330.0_f64 }).min((viewport[2] - 24.0).max(220.0));
    let h = 40.0;
    let x = viewport[0] + (viewport[2] - w) * 0.5;
    let y = viewport[1] + 14.0;
    let btn_h = 26.0;
    let btn_y = y + (h - btn_h) * 0.5;
    let stop_w = 56.0;
    let stop_rect = [x + w - stop_w - 8.0, btn_y, stop_w, btn_h];
    let mute_rect = show_mute.then(|| {
        let mute_w = 74.0;
        [stop_rect[0] - mute_w - 6.0, btn_y, mute_w, btn_h]
    });
    HudPillLayout {
        pill_rect: [x, y, w, h],
        mute_rect,
        stop_rect,
    }
}

/// User or window-tracker events generated by the overlay back to the session.
#[derive(Debug, Clone, PartialEq)]
pub enum OverlayAction {
    /// User clicked Approve or Cancel directly on the floating confirmation pill.
    ConfirmReply { confirm_id: String, approved: bool },
    /// User dismissed one drawing (via hover `×` or right-click) or its window closed.
    DismissDrawing { internal_id: u64, by_user: bool },
    /// The drawing's anchor window moved by `(dx, dy)` screen pixels.
    ShiftDrawing { internal_id: u64, dx: f64, dy: f64 },
    /// Dragged window settled (~0.5 s): notify the brain with one `draw.event` `moved`.
    DrawingsMovedSettled { internal_ids: Vec<u64> },
    /// User clicked Pause/Resume on the floating top-center HUD pill.
    HudToggleMute,
    /// User clicked Stop on the floating top-center HUD pill.
    HudStop,
}

/// One active drawing on the screen.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawItem {
    pub internal_id: u64,
    pub name: Option<String>,
    pub shape: DrawShape,
    pub geometry: ScreenGeometry,
    pub step: Option<i64>,
    pub text: Option<String>,
    pub color: Rgba,
    pub width: f64,
    pub keep: bool,
    pub straight: bool,
    pub speed: f64,
    pub created_at: f64,
    pub life_s: f64,
}

impl DrawItem {
    /// Current opacity (0.0..=1.0) at wall-clock `now`.
    pub fn opacity(&self, now: f64) -> f64 {
        if self.keep {
            return 1.0;
        }
        let age = (now - self.created_at).max(0.0);
        if age <= self.life_s {
            1.0
        } else {
            (1.0 - (age - self.life_s) / FADE_S).clamp(0.0, 1.0)
        }
    }

    pub fn is_expired(&self, now: f64) -> bool {
        !self.keep && (now - self.created_at) >= self.life_s + FADE_S
    }
}

/// Resolve a `DrawSpec` into global screen coordinates using either `mapping`
/// or an `#N` element's frame-pixel rect `[x, y, w, h]`.
pub fn resolve_geometry(
    spec: &DrawSpec,
    mapping: &Mapping,
    element_rect_frame: Option<[f64; 4]>,
) -> Result<ScreenGeometry, String> {
    let sx = mapping.region[2] / mapping.frame[0].max(1) as f64;
    let sy = mapping.region[3] / mapping.frame[1].max(1) as f64;
    let map_pt = |fx: f64, fy: f64| -> [f64; 2] { [mapping.region[0] + fx * sx, mapping.region[1] + fy * sy] };
    let map_rect = |r: [f64; 4]| -> [f64; 4] {
        [
            mapping.region[0] + r[0] * sx,
            mapping.region[1] + r[1] * sy,
            (r[2] * sx).max(2.0),
            (r[3] * sy).max(2.0),
        ]
    };

    if let Some(el_r) = element_rect_frame {
        let sr = map_rect(el_r);
        let cx = sr[0] + sr[2] * 0.5;
        let cy = sr[1] + sr[3] * 0.5;
        return Ok(match spec.shape {
            DrawShape::Box | DrawShape::Highlight | DrawShape::Ellipse => ScreenGeometry::Rect(sr),
            DrawShape::Circle => ScreenGeometry::Circle {
                cx,
                cy,
                r: (sr[2].hypot(sr[3]) * 0.5).max(16.0),
            },
            DrawShape::Arrow => ScreenGeometry::Line {
                x1: (sr[0] - 56.0).max(mapping.region[0] + 12.0),
                y1: (sr[1] - 42.0).max(mapping.region[1] + 12.0),
                x2: cx,
                y2: cy,
            },
            DrawShape::Step | DrawShape::Label | DrawShape::Card | DrawShape::Answer => {
                ScreenGeometry::Point([sr[0], sr[1]])
            }
            _ => ScreenGeometry::Rect(sr),
        });
    }

    match spec.shape {
        DrawShape::Box | DrawShape::Highlight | DrawShape::Ellipse | DrawShape::Erase => {
            Ok(ScreenGeometry::Rect(map_rect([
                spec.nums[0] as f64,
                spec.nums[1] as f64,
                spec.nums[2] as f64,
                spec.nums[3] as f64,
            ])))
        }
        DrawShape::Circle => {
            let [cx, cy] = map_pt(spec.nums[0] as f64, spec.nums[1] as f64);
            let r = (spec.nums[2] as f64 * (sx + sy) * 0.5).max(4.0);
            Ok(ScreenGeometry::Circle { cx, cy, r })
        }
        DrawShape::Line | DrawShape::Arrow => {
            let [x1, y1] = map_pt(spec.nums[0] as f64, spec.nums[1] as f64);
            let [x2, y2] = map_pt(spec.nums[2] as f64, spec.nums[3] as f64);
            Ok(ScreenGeometry::Line { x1, y1, x2, y2 })
        }
        DrawShape::Stroke => {
            let mut pts = Vec::with_capacity(spec.nums.len() / 2);
            for pair in spec.nums.chunks_exact(2) {
                pts.push(map_pt(pair[0] as f64, pair[1] as f64));
            }
            Ok(ScreenGeometry::Polyline(pts))
        }
        DrawShape::Pen | DrawShape::Marker => {
            let mut pts = Vec::with_capacity(spec.nums.len() / 2);
            let mut x = spec.nums[0] as f64;
            let mut y = spec.nums[1] as f64;
            pts.push(map_pt(x, y));
            for delta in spec.nums[2..].chunks_exact(2) {
                x += delta[0] as f64;
                y += delta[1] as f64;
                pts.push(map_pt(x, y));
            }
            Ok(ScreenGeometry::Polyline(pts))
        }
        DrawShape::Step | DrawShape::Label | DrawShape::Card | DrawShape::Text => {
            Ok(ScreenGeometry::Point(map_pt(spec.nums[0] as f64, spec.nums[1] as f64)))
        }
        DrawShape::Answer => {
            if spec.nums.len() == 2 {
                Ok(ScreenGeometry::Point(map_pt(spec.nums[0] as f64, spec.nums[1] as f64)))
            } else {
                let w = 420.0_f64.min(mapping.region[2] * 0.45).max(260.0);
                let h = 220.0_f64.min(mapping.region[3] * 0.45).max(120.0);
                let x = mapping.region[0] + mapping.region[2] - w - 28.0;
                let y = mapping.region[1] + 56.0;
                Ok(ScreenGeometry::FloatingCard([x, y, w, h]))
            }
        }
    }
}

/// Manages active drawings, limits (`24` on screen, `8` kept), pause state, and expiration.
#[derive(Debug, Default)]
pub struct DrawBoard {
    items: Vec<DrawItem>,
    next_id: u64,
    pub paused: bool,
}

impl DrawBoard {
    pub fn items(&self) -> &[DrawItem] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn expire(&mut self, now: f64) -> bool {
        let before = self.items.len();
        self.items.retain(|it| !it.is_expired(now));
        self.items.len() != before
    }

    /// Add one drawing, checking pause, password-field overlap, and screen/kept limits.
    pub fn add(
        &mut self,
        spec: &DrawSpec,
        geometry: ScreenGeometry,
        now: f64,
        secure_rects: &[[f64; 4]],
    ) -> Result<&DrawItem, String> {
        if self.paused {
            return Err("draw_paused: the user turned drawing off".into());
        }
        self.expire(now);

        let bounds = geometry.bounds();
        if secure_rects.iter().any(|&sr| rects_intersect(bounds, sr)) {
            return Err("draw_secure_field: drawing would cover a password field".into());
        }

        // Replace an existing item with the same `@id`.
        if let Some(ref name) = spec.id {
            self.items.retain(|it| it.name.as_deref() != Some(name.as_str()));
        }

        let kept_count = self.items.iter().filter(|it| it.keep).count();
        if spec.keep && kept_count >= MAX_KEPT {
            return Err(format!("draw_limit: at most {MAX_KEPT} kept drawings on screen"));
        }

        while self.items.len() >= MAX_ON_SCREEN {
            if let Some(idx) = self.items.iter().position(|it| !it.keep) {
                self.items.remove(idx);
            } else {
                return Err(format!("draw_limit: at most {MAX_ON_SCREEN} drawings on screen"));
            }
        }

        self.next_id += 1;
        let default_width = match spec.shape {
            DrawShape::Marker => 16.0,
            DrawShape::Pen | DrawShape::Stroke => 3.5,
            _ => 3.0,
        };
        let life_s = match spec.shape {
            DrawShape::Answer | DrawShape::Card => 12.0,
            _ => DEFAULT_LIFE_S,
        };
        self.items.push(DrawItem {
            internal_id: self.next_id,
            name: spec.id.clone(),
            shape: spec.shape,
            geometry,
            step: spec.step,
            text: spec.text.clone(),
            color: spec.color,
            width: spec.width.map_or(default_width, |w| w as f64),
            keep: spec.keep,
            straight: spec.straight,
            speed: spec.speed.map_or(700.0, |s| s as f64),
            created_at: now,
            life_s,
        });
        Ok(self.items.last().expect("just pushed"))
    }

    /// `erase @id`
    pub fn erase_id(&mut self, id: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|it| it.name.as_deref() != Some(id));
        self.items.len() != before
    }

    /// `erase X Y W H` (global screen rect)
    pub fn erase_rect(&mut self, rect: [f64; 4]) -> usize {
        let before = self.items.len();
        self.items.retain(|it| !rects_intersect(it.geometry.bounds(), rect));
        before - self.items.len()
    }

    /// Dismiss one drawing by `internal_id` (click `×` or window closed).
    pub fn dismiss_internal_id(&mut self, internal_id: u64) -> Option<DrawItem> {
        let idx = self.items.iter().position(|it| it.internal_id == internal_id)?;
        Some(self.items.remove(idx))
    }

    /// Shift one drawing by `(dx, dy)` screen pixels (window tracking).
    pub fn shift_item(&mut self, internal_id: u64, dx: f64, dy: f64) -> bool {
        if let Some(it) = self.items.iter_mut().find(|it| it.internal_id == internal_id) {
            it.geometry.shift(dx, dy);
            return true;
        }
        false
    }

    /// Collect `@id` names for a list of internal IDs (for `draw.event` `moved`).
    pub fn names_for(&self, internal_ids: &[u64]) -> Vec<String> {
        self.items
            .iter()
            .filter(|it| internal_ids.contains(&it.internal_id))
            .filter_map(|it| it.name.clone())
            .collect()
    }

    /// Clear all drawings, returning the `@id`s that were cleared (if any) and count.
    pub fn clear(&mut self) -> (usize, Vec<String>) {
        let count = self.items.len();
        let ids: Vec<String> = self.items.iter().filter_map(|it| it.name.clone()).collect();
        self.items.clear();
        (count, ids)
    }
}

/// The 7 companion states rendered by the transparent overlay cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompanionState {
    #[default]
    Idle,
    Listening,
    Thinking,
    Working,
    Paused,
    Error,
    Done,
}

impl CompanionState {
    pub fn from_label(label: &str) -> Self {
        let low = label.to_ascii_lowercase();
        if low.contains("listen") || low.contains("live") {
            Self::Listening
        } else if low.contains("think") || low.contains("plan") {
            Self::Thinking
        } else if low.contains("work") || low.contains("act") || low.contains("click") || low.contains("typ") {
            Self::Working
        } else if low.contains("pause") || low.contains("confirm") || low.contains("wait") {
            Self::Paused
        } else if low.contains("err") || low.contains("stop") || low.contains("fail") {
            Self::Error
        } else if low.contains("done") || low.contains("finish") {
            Self::Done
        } else {
            Self::Idle
        }
    }
}

/// Live visual state of the companion cursor + floating status pill.
#[derive(Debug, Clone, PartialEq)]
pub struct CompanionPose {
    pub visible: bool,
    pub state: CompanionState,
    /// Target screen coordinate (x, y) in virtual desktop pixels.
    pub target: Option<[f64; 2]>,
    pub mic_level: f32,
    pub label: Option<String>,
    pub bubble: Option<String>,
    pub confirm: Option<ConfirmPill>,
    pub hud: Option<HudPill>,
    pub ripple_at: Option<([f64; 2], f64)>,
}

impl Default for CompanionPose {
    fn default() -> Self {
        Self {
            visible: false,
            state: CompanionState::Idle,
            target: None,
            mic_level: 0.0,
            label: None,
            bubble: None,
            confirm: None,
            hud: None,
            ripple_at: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_mapping() -> Mapping {
        Mapping {
            region: [0.0, 0.0, 1920.0, 1080.0],
            frame: [1280, 720],
        }
    }

    #[test]
    fn parses_all_shapes_aliases_and_options() {
        assert_eq!(parse_draw("clear").unwrap(), DrawCommand::Clear);

        let DrawCommand::Spec(b) = parse_draw(r#"rect 10 20 100 50 "Click here" @btn1 blue keep width=4"#).unwrap()
        else {
            panic!("expected spec");
        };
        assert_eq!(b.shape, DrawShape::Box);
        assert_eq!(b.nums, vec![10, 20, 100, 50]);
        assert_eq!(b.text.as_deref(), Some("Click here"));
        assert_eq!(b.id.as_deref(), Some("btn1"));
        assert_eq!(b.color, Rgba::from_name("blue").unwrap());
        assert!(b.keep);
        assert_eq!(b.width, Some(4));

        let DrawCommand::Spec(a) = parse_draw(r#"arrow 10 20 200 300 "Go" straight color=#ff0088cc"#).unwrap() else {
            panic!("expected arrow");
        };
        assert!(a.straight);
        assert_eq!(
            a.color,
            Rgba {
                r: 0xff,
                g: 0x00,
                b: 0x88,
                a: 0xcc
            }
        );

        let DrawCommand::Spec(s) = parse_draw(r#"step 3 #12 "Open Settings" icon=gear"#).unwrap() else {
            panic!("expected step");
        };
        assert_eq!(s.step, Some(3));
        assert_eq!(s.element, Some(12));
        assert_eq!(s.icon.as_deref(), Some("gear"));

        let DrawCommand::Spec(m) = parse_draw("highlighter 100 200 50 0 50 10 speed=fast width=12").unwrap() else {
            panic!("expected marker");
        };
        assert_eq!(m.shape, DrawShape::Marker);
        assert_eq!(m.speed, Some(1600));
        assert_eq!(m.width, Some(12));

        let DrawCommand::Spec(ans) =
            parse_draw(r#"answer "See [Docs](https://example.com) and <https://a.test>""#).unwrap()
        else {
            panic!("expected answer");
        };
        assert_eq!(ans.text.as_deref(), Some("See Docs and https://a.test"));
    }

    #[test]
    fn rejects_secret_prompts_low_alpha_and_system_icons() {
        assert!(parse_draw(r#"card 10 20 "Please enter your password now""#).is_err());
        assert!(parse_draw(r#"label 10 20 "Type your 2FA code""#).is_err());
        assert!(parse_draw("box 10 20 30 40 color=#ff000010").is_err());
        assert!(parse_draw(r#"label 10 20 "System" icon=apple.logo"#).is_err());
    }

    #[test]
    fn board_enforces_limits_pause_id_replace_and_secure_fields() {
        let mut board = DrawBoard::default();
        let m = test_mapping();

        // Password collision check (`draw_secure_field`).
        let DrawCommand::Spec(s) = parse_draw("box 100 100 100 40").unwrap() else {
            panic!();
        };
        let geom = resolve_geometry(&s, &m, None).unwrap();
        let err = board
            .add(&s, geom.clone(), 0.0, &[[140.0, 140.0, 200.0, 50.0]])
            .unwrap_err();
        assert!(err.starts_with("draw_secure_field"));

        // Succeeds away from password fields.
        board.add(&s, geom, 0.0, &[[800.0, 800.0, 100.0, 30.0]]).unwrap();
        assert_eq!(board.items().len(), 1);

        // Top-center floating HUD layout keeps Stop and Pause/Resume inside pill bounds.
        let vp = [0.0, 0.0, 1920.0, 1080.0];
        let hud = hud_pill_layout(vp, true);
        let mute = hud.mute_rect.expect("mute button when live");
        assert!(point_in_rect(mute[0] + 4.0, mute[1] + 4.0, hud.pill_rect));
        assert!(point_in_rect(
            hud.stop_rect[0] + 4.0,
            hud.stop_rect[1] + 4.0,
            hud.pill_rect
        ));
        assert!(!rects_intersect(mute, hud.stop_rect));

        // Kept limit (8).
        for k in 0..MAX_KEPT {
            let DrawCommand::Spec(sp) = parse_draw(&format!("box {} 10 20 20 keep @k{k}", k * 30)).unwrap() else {
                panic!();
            };
            let g = resolve_geometry(&sp, &m, None).unwrap();
            board.add(&sp, g, 1.0, &[]).unwrap();
        }
        let DrawCommand::Spec(extra) = parse_draw("box 500 10 20 20 keep @extra").unwrap() else {
            panic!();
        };
        let g = resolve_geometry(&extra, &m, None).unwrap();
        assert!(board.add(&extra, g, 1.0, &[]).unwrap_err().starts_with("draw_limit"));

        // Replacing same @id succeeds even at kept cap.
        let DrawCommand::Spec(repl) = parse_draw("box 600 10 20 20 keep @k0").unwrap() else {
            panic!();
        };
        let g = resolve_geometry(&repl, &m, None).unwrap();
        board.add(&repl, g, 1.0, &[]).unwrap();

        // Erase by id.
        assert!(board.erase_id("k0"));
        assert!(!board.erase_id("k0"));

        // Paused refuses new drawings.
        board.paused = true;
        let DrawCommand::Spec(p) = parse_draw("circle 50 50 20").unwrap() else {
            panic!();
        };
        let g = resolve_geometry(&p, &m, None).unwrap();
        assert!(board.add(&p, g, 2.0, &[]).unwrap_err().starts_with("draw_paused"));
    }

    #[test]
    fn hit_test_keeps_box_interior_click_through_and_lays_out_buttons() {
        let viewport = [0.0, 0.0, 1920.0, 1080.0];
        let mut item = DrawItem {
            internal_id: 7,
            name: Some("btn".into()),
            shape: DrawShape::Box,
            geometry: ScreenGeometry::Rect([200.0, 200.0, 160.0, 80.0]),
            step: None,
            text: Some("Click".into()),
            color: Rgba::CORAL,
            width: 3.0,
            keep: false,
            straight: false,
            speed: 700.0,
            created_at: 0.0,
            life_s: 6.0,
        };
        // Outline matches, center stays click-through!
        assert!(hit_test_item(200.0, 240.0, &item, viewport));
        assert!(!hit_test_item(280.0, 240.0, &item, viewport));

        // Shift moves geometry cleanly.
        item.geometry.shift(40.0, -20.0);
        assert_eq!(item.geometry, ScreenGeometry::Rect([240.0, 180.0, 160.0, 80.0]));

        // Confirm pill stays inside viewport even near right edge.
        let layout = confirm_pill_layout([1880.0, 400.0], viewport);
        assert!(layout.pill_rect[0] + layout.pill_rect[2] <= viewport[2]);
        assert!(point_in_rect(
            layout.approve_rect[0] + 10.0,
            layout.approve_rect[1] + 10.0,
            layout.approve_rect
        ));
    }
}

//! Storage and convenience methods for NBT compound tags.

#[cfg(not(feature = "btreemap"))]
pub use std::collections::hash_map::{self as internal_map, HashMap as InternalMap};

#[cfg(feature = "btreemap")]
pub use std::collections::btree_map::{self as internal_map, BTreeMap as InternalMap};

use std::fmt::{Display, Formatter, Write};
use uuid::Uuid;

use crate::deserializer::NbtReadHelper;
use crate::serializer::NbtWriteHelper;
use crate::tag::NbtTag;
use crate::{END_ID, Error, Nbt};

use std::io::ErrorKind;

#[macro_export]
/// Creates an [`NbtTag::Compound`](crate::tag::NbtTag::Compound) from key-value pairs.
///
/// The macro also accepts an empty invocation to create an empty compound tag.
macro_rules! nbt_compound_tag {
    { $($key:literal : $tag:expr),+ $(,)* } => {
        {
            let mut compound = NbtCompound::new();
            $( compound.put($key, $tag); )+
            NbtTag::Compound(compound)
        }
    };
    // For empty compounds
    {} => {
        NbtTag::Compound(NbtCompound::new())
    };
}

/// Represents a Compound NBT tag, effectively a hash map.
///
/// At runtime, this uses a `HashMap<String, NbtTag>`, which does not preserve insertion order,
/// just like Minecraft: Java Edition, but it does mean lookups are O(1).
///
/// With the `btreemap` feature (used for codegen), a `BTreeMap` is used,
/// so keys are sorted at insert and serialization is deterministic.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NbtCompound {
    pub child_tags: InternalMap<Box<str>, NbtTag>,
}

impl NbtCompound {
    /// Creates an empty compound.
    #[must_use]
    #[cfg_attr(
        feature = "btreemap",
        expect(
            clippy::missing_const_for_fn,
            reason = "`HashMap` may be used for `InternalMap`, which isn't `const` `new`"
        )
    )]
    pub fn new() -> Self {
        Self {
            child_tags: InternalMap::new(),
        }
    }

    /// Advances a reader past a compound's payload without allocating its tags.
    pub fn skip_content<'a, R: NbtReadHelper<'a>>(reader: &mut R) -> Result<(), Error> {
        Self::skip_content_depth(reader, 0)
    }

    /// Advances a reader past a compound's payload with depth tracking.
    pub fn skip_content_depth<'a, R: NbtReadHelper<'a>>(
        reader: &mut R,
        depth: usize,
    ) -> Result<(), Error> {
        if depth > crate::MAX_NBT_DEPTH {
            return Err(Error::MaxDepthExceeded);
        }

        loop {
            let tag_id = match reader.get_u8() {
                Ok(id) => id,
                Err(Error::Incomplete(e)) if e.kind() == ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(e),
            };

            if tag_id == END_ID {
                break;
            }

            reader.skip_string()?;

            // Skip Value
            NbtTag::skip_data_depth(reader, tag_id, depth + 1)?;
        }

        Ok(())
    }

    /// Deserializes a compound payload, starting after the compound's name.
    pub fn deserialize_content<'a, R: NbtReadHelper<'a>>(reader: &mut R) -> Result<Self, Error> {
        Self::deserialize_content_depth(reader, 0)
    }

    /// Deserializes a compound payload with depth tracking.
    pub fn deserialize_content_depth<'a, R: NbtReadHelper<'a>>(
        reader: &mut R,
        depth: usize,
    ) -> Result<Self, Error> {
        if depth > crate::MAX_NBT_DEPTH {
            return Err(Error::MaxDepthExceeded);
        }

        let mut compound = Self::new();

        loop {
            let tag_id = match reader.get_u8() {
                Ok(id) => id,
                Err(Error::Incomplete(e)) if e.kind() == ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(e),
            };

            if tag_id == END_ID {
                break;
            }

            let name = reader.get_string()?;
            let tag = NbtTag::deserialize_data_depth(reader, tag_id, depth + 1)?;

            compound.child_tags.insert(name.into(), tag);
        }

        Ok(compound)
    }

    /// Serializes the compound's entries followed by an end tag.
    pub fn serialize_content<W: NbtWriteHelper>(self, w: &mut W) -> Result<(), Error> {
        for (name, tag) in self.child_tags {
            w.write_u8(tag.get_type_id())?;
            w.write_string(&name)?;
            tag.serialize_data(w)?;
        }
        w.write_u8(END_ID)?;
        Ok(())
    }

    /// Returns `true` when the compound contains no child tags.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.child_tags.is_empty()
    }

    /// Inserts or replaces a tag for `name`.
    pub fn put(&mut self, name: &str, value: impl Into<NbtTag>) {
        self.child_tags.insert(name.into(), value.into());
    }

    /// Inserts a string tag when `name` is not already present.
    pub fn put_string(&mut self, name: &str, value: String) {
        self.put(name, NbtTag::String(value.into()));
    }

    /// Inserts a list tag when `name` is not already present.
    pub fn put_list(&mut self, name: &str, value: Vec<NbtTag>) {
        self.put(name, NbtTag::List(value));
    }

    /// Inserts a byte tag when `name` is not already present.
    pub fn put_byte(&mut self, name: &str, value: i8) {
        self.put(name, NbtTag::Byte(value));
    }

    /// Inserts a boolean encoded as a byte tag when `name` is not already present.
    pub fn put_bool(&mut self, name: &str, value: bool) {
        self.put(name, NbtTag::Byte(i8::from(value)));
    }

    /// Inserts a short tag when `name` is not already present.
    pub fn put_short(&mut self, name: &str, value: i16) {
        self.put(name, NbtTag::Short(value));
    }

    /// Inserts an integer tag when `name` is not already present.
    pub fn put_int(&mut self, name: &str, value: i32) {
        self.put(name, NbtTag::Int(value));
    }
    /// Inserts a long tag when `name` is not already present.
    pub fn put_long(&mut self, name: &str, value: i64) {
        self.put(name, NbtTag::Long(value));
    }

    /// Inserts a float tag when `name` is not already present.
    pub fn put_float(&mut self, name: &str, value: f32) {
        self.put(name, NbtTag::Float(value));
    }

    /// Inserts a double tag when `name` is not already present.
    pub fn put_double(&mut self, name: &str, value: f64) {
        self.put(name, NbtTag::Double(value));
    }

    /// Inserts a compound tag when `name` is not already present.
    pub fn put_compound(&mut self, name: &str, value: Self) {
        self.put(name, NbtTag::Compound(value));
    }

    /// Stores a UUID as a 4-element int array, most significant bits first
    /// (the vanilla `UUID` layout).
    pub fn put_uuid(&mut self, name: &str, value: Uuid) {
        self.put(name, NbtTag::uuid(value));
    }

    /// Copies `other`'s tags into this compound, merging nested compounds (vanilla `CompoundTag.merge`).
    pub fn merge(&mut self, other: &Self) {
        for (name, tag) in &other.child_tags {
            match (tag, self.child_tags.get_mut(name)) {
                (NbtTag::Compound(from), Some(NbtTag::Compound(into))) => into.merge(from),
                _ => {
                    self.child_tags.insert(name.clone(), tag.clone());
                }
            }
        }
    }

    /// Returns the named byte value, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_byte(&self, name: &str) -> Option<i8> {
        self.get(name).and_then(super::tag::NbtTag::extract_byte)
    }

    /// Reads any numeric tag using vanilla's `NumericTag.byteValue`.
    #[must_use]
    pub fn get_numeric_byte(&self, name: &str) -> Option<i8> {
        match self.get(name)? {
            NbtTag::Float(value) => Some(value.floor() as i8),
            NbtTag::Double(value) => Some(value.floor() as i8),
            tag => tag.as_numeric_int().map(|value| value as i8),
        }
    }

    /// Returns the named tag.
    #[inline]
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&NbtTag> {
        self.child_tags.get(name)
    }

    /// Returns whether the compound contains `name`.
    #[inline]
    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.child_tags.contains_key(name)
    }

    /// Returns the named short value, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_short(&self, name: &str) -> Option<i16> {
        self.get(name).and_then(super::tag::NbtTag::extract_short)
    }

    /// Returns any named numeric value as a short
    #[must_use]
    pub fn get_numeric_short(&self, name: &str) -> Option<i16> {
        self.get(name)
            .and_then(super::tag::NbtTag::as_numeric_short)
    }

    /// Returns any named numeric value as an int
    #[must_use]
    pub fn get_numeric_int(&self, name: &str) -> Option<i32> {
        self.get(name).and_then(super::tag::NbtTag::as_numeric_int)
    }

    /// Returns the named integer value, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_int(&self, name: &str) -> Option<i32> {
        self.get(name).and_then(super::tag::NbtTag::extract_int)
    }

    /// Returns the named long value, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_long(&self, name: &str) -> Option<i64> {
        self.get(name).and_then(super::tag::NbtTag::extract_long)
    }

    /// Returns the named float value, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_float(&self, name: &str) -> Option<f32> {
        self.get(name).and_then(super::tag::NbtTag::extract_float)
    }

    /// Returns any named numeric value as a float
    #[must_use]
    pub fn get_numeric_float(&self, name: &str) -> Option<f32> {
        self.get(name)
            .and_then(super::tag::NbtTag::as_numeric_float)
    }

    /// Returns any named numeric value as a double
    #[must_use]
    pub fn get_numeric_double(&self, name: &str) -> Option<f64> {
        self.get(name)
            .and_then(super::tag::NbtTag::as_numeric_double)
    }

    /// Returns the named double value, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_double(&self, name: &str) -> Option<f64> {
        self.get(name).and_then(super::tag::NbtTag::extract_double)
    }

    /// Returns the named byte as a boolean, where zero is `false`.
    #[must_use]
    pub fn get_bool(&self, name: &str) -> Option<bool> {
        self.get(name).and_then(super::tag::NbtTag::extract_bool)
    }

    /// Returns the named string, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_string(&self, name: &str) -> Option<&str> {
        self.get(name).and_then(|tag| tag.extract_string())
    }

    /// Returns the named list, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_list(&self, name: &str) -> Option<&[NbtTag]> {
        self.get(name).and_then(|tag| tag.extract_list())
    }

    /// Returns the named compound, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_compound(&self, name: &str) -> Option<&Self> {
        self.get(name).and_then(|tag| tag.extract_compound())
    }

    /// Returns the named byte array, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_byte_array(&self, name: &str) -> Option<&[i8]> {
        self.get(name).and_then(|tag| tag.extract_byte_array())
    }

    /// Returns the named integer array, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_int_array(&self, name: &str) -> Option<&[i32]> {
        self.get(name).and_then(|tag| tag.extract_int_array())
    }

    /// Returns the named long array, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_long_array(&self, name: &str) -> Option<&[i64]> {
        self.get(name).and_then(|tag| tag.extract_long_array())
    }

    /// Reads a UUID stored as a 4-element int array, most significant bits
    /// first (the vanilla `UUID` layout written by [`Self::put_uuid`]).
    #[must_use]
    pub fn get_uuid(&self, name: &str) -> Option<Uuid> {
        self.get(name).and_then(NbtTag::extract_uuid)
    }
}

impl From<Nbt> for NbtCompound {
    fn from(value: Nbt) -> Self {
        value.root_tag
    }
}

impl FromIterator<(String, NbtTag)> for NbtCompound {
    fn from_iter<T: IntoIterator<Item = (String, NbtTag)>>(iter: T) -> Self {
        let mut compound = Self::new();
        for (key, value) in iter {
            compound.put(&key, value);
        }
        compound
    }
}

impl FromIterator<(Box<str>, NbtTag)> for NbtCompound {
    fn from_iter<T: IntoIterator<Item = (Box<str>, NbtTag)>>(iter: T) -> Self {
        let mut compound = Self::new();
        for (key, value) in iter {
            compound.child_tags.insert(key, value);
        }
        compound
    }
}

impl IntoIterator for NbtCompound {
    type Item = (Box<str>, NbtTag);
    type IntoIter = internal_map::IntoIter<Box<str>, NbtTag>;

    fn into_iter(self) -> Self::IntoIter {
        self.child_tags.into_iter()
    }
}

impl Extend<(String, NbtTag)> for NbtCompound {
    fn extend<T: IntoIterator<Item = (String, NbtTag)>>(&mut self, iter: T) {
        for (key, value) in iter {
            self.put(&key, value);
        }
    }
}

impl Extend<(Box<str>, NbtTag)> for NbtCompound {
    fn extend<T: IntoIterator<Item = (Box<str>, NbtTag)>>(&mut self, iter: T) {
        self.child_tags.extend(iter);
    }
}

// Rust's AsRef is currently not reflexive so we need to implement it manually
impl AsRef<Self> for NbtCompound {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl From<NbtCompound> for NbtTag {
    fn from(value: NbtCompound) -> Self {
        Self::Compound(value)
    }
}

/// Vanilla `StringTag.quoteAndEscape`: double quotes, unless a double quote comes first.
fn write_quoted(f: &mut Formatter<'_>, input: &str) -> std::fmt::Result {
    let quote = match input.chars().find(|c| matches!(c, '"' | '\'')) {
        Some('"') => '\'',
        _ => '"',
    };
    f.write_char(quote)?;
    for c in input.chars() {
        match c {
            '\\' => f.write_str("\\\\")?,
            '\u{8}' => f.write_str("\\b")?,
            '\t' => f.write_str("\\t")?,
            '\n' => f.write_str("\\n")?,
            '\u{c}' => f.write_str("\\f")?,
            '\r' => f.write_str("\\r")?,
            c if c < ' ' => write!(f, "\\x{:02x}", u32::from(c))?,
            c if c == quote => write!(f, "\\{c}")?,
            c => f.write_char(c)?,
        }
    }
    f.write_char(quote)
}

/// Vanilla `StringTagVisitor.handleKeyEscape`.
fn write_key(f: &mut Formatter<'_>, key: &str) -> std::fmt::Result {
    let plain = key.starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '.' | '_'))
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
        && !key.eq_ignore_ascii_case("true")
        && !key.eq_ignore_ascii_case("false");
    if plain {
        f.write_str(key)
    } else {
        write_quoted(f, key)
    }
}

/// Java's `Double.toString` layout for a number Rust already wrote with the fewest digits.
fn write_java_float(
    f: &mut Formatter<'_>,
    magnitude: f64,
    plain: &str,
    scientific: &str,
) -> std::fmt::Result {
    if magnitude.is_nan() {
        return f.write_str("NaN");
    }
    if magnitude.is_infinite() {
        return f.write_str(if plain.starts_with('-') {
            "-Infinity"
        } else {
            "Infinity"
        });
    }
    if magnitude == 0.0 || (1.0e-3..1.0e7).contains(&magnitude) {
        return f.write_str(plain);
    }
    let (mantissa, exponent) = scientific.split_once('E').unwrap_or((scientific, "0"));
    let fraction = if mantissa.contains('.') { "" } else { ".0" };
    write!(f, "{mantissa}{fraction}E{exponent}")
}

fn write_separated<T>(
    f: &mut Formatter<'_>,
    items: impl IntoIterator<Item = T>,
    mut write_item: impl FnMut(&mut Formatter<'_>, T) -> std::fmt::Result,
) -> std::fmt::Result {
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            f.write_char(',')?;
        }
        write_item(f, item)?;
    }
    Ok(())
}

/// SNBT like vanilla `StringTagVisitor`, with sorted keys.
impl Display for NbtCompound {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        let mut entries: Vec<_> = self.child_tags.iter().collect();
        entries.sort_by_key(|(name, _)| *name);
        f.write_char('{')?;
        write_separated(f, entries, |f, (key, value)| {
            write_key(f, key)?;
            write!(f, ":{value}")
        })?;
        f.write_char('}')
    }
}

impl Display for NbtTag {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::End => f.write_str("END"),
            Self::Byte(v) => write!(f, "{v}b"),
            Self::Short(v) => write!(f, "{v}s"),
            Self::Int(v) => write!(f, "{v}"),
            Self::Long(v) => write!(f, "{v}L"),
            Self::Float(v) => {
                write_java_float(f, f64::from(v.abs()), &format!("{v:?}"), &format!("{v:E}"))?;
                f.write_char('f')
            }
            Self::Double(v) => {
                write_java_float(f, v.abs(), &format!("{v:?}"), &format!("{v:E}"))?;
                f.write_char('d')
            }
            Self::String(v) => write_quoted(f, v),
            Self::Compound(v) => write!(f, "{v}"),
            Self::ByteArray(v) => {
                f.write_str("[B;")?;
                write_separated(f, v.iter(), |f, byte| write!(f, "{byte}B"))?;
                f.write_char(']')
            }
            Self::List(v) => {
                f.write_char('[')?;
                write_separated(f, v, |f, tag| write!(f, "{tag}"))?;
                f.write_char(']')
            }
            Self::IntArray(v) => {
                f.write_str("[I;")?;
                write_separated(f, v, |f, int| write!(f, "{int}"))?;
                f.write_char(']')
            }
            Self::LongArray(v) => {
                f.write_str("[L;")?;
                write_separated(f, v, |f, long| write!(f, "{long}L"))?;
                f.write_char(']')
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::NbtCompound;
    use uuid::Uuid;

    #[test]
    fn numeric_short_saturates_floating_point_tags() {
        let mut nbt = NbtCompound::new();
        nbt.put_float("high", 32_768.0);
        nbt.put_double("low", -32_768.5);
        nbt.put_int("integer", 32_768);

        assert_eq!(nbt.get_numeric_short("high"), Some(i16::MAX));
        assert_eq!(nbt.get_numeric_short("low"), Some(i16::MIN));
        assert_eq!(nbt.get_numeric_short("integer"), Some(i16::MIN));
    }

    #[test]
    fn uuid_int_array_round_trip() {
        let original = Uuid::from_u128(0x0123_4567_89ab_cdef_fedc_ba98_7654_3210);
        let mut nbt = NbtCompound::new();
        nbt.put_uuid("UUID", original);
        assert_eq!(nbt.get_uuid("UUID"), Some(original));

        // Missing or malformed entries fall back to None.
        assert_eq!(nbt.get_uuid("missing"), None);
        let mut short = NbtCompound::new();
        short.put("UUID", crate::tag::NbtTag::IntArray(vec![1, 2, 3]));
        assert_eq!(short.get_uuid("UUID"), None);
    }

    #[test]
    fn snbt_matches_vanilla_string_tag_visitor() {
        use crate::tag::NbtTag;
        for (tag, expected) in [
            (NbtTag::Double(1.0), "1.0d"),
            (NbtTag::Double(1.0e7), "1.0E7d"),
            (NbtTag::Double(1.25e-4), "1.25E-4d"),
            (NbtTag::Float(0.1), "0.1f"),
            (NbtTag::LongArray(vec![1, 2]), "[L;1L,2L]"),
            (
                NbtTag::String(r#"say "hi" it's"#.into()),
                r#"'say "hi" it\'s'"#,
            ),
            (NbtTag::String("a\\b\n".into()), r#""a\\b\n""#),
        ] {
            assert_eq!(tag.to_string(), expected);
        }
        let mut nbt = NbtCompound::new();
        nbt.put("b c", NbtTag::Int(1));
        nbt.put("a", NbtTag::List(vec![NbtTag::Byte(1), NbtTag::Byte(2)]));
        nbt.put("true", NbtTag::Short(3));
        assert_eq!(nbt.to_string(), r#"{a:[1b,2b],"b c":1,"true":3s}"#);
    }
}

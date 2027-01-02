//! Pure-data HTML reflected-attribute descriptor types shared across JS engine backends.

#[derive(Clone, Copy)]
pub enum ReflectKind {
    String,
    StringNte,
    BoolPresence,
    BoolTrueFalse,
    Enum,
    UnsignedLong,
    UnsignedLongDim,
    UlongDef,
    Long,
    Crossorigin,
    Url,
}

#[derive(Clone, Copy)]
pub struct ReflectSpec {
    pub iface: &'static str,
    pub member: &'static str,
    pub attr: &'static str,
    pub kind: ReflectKind,
    /// string default; enum missing-state value
    pub default: &'static str,
    /// enum invalid-state value
    pub invalid: &'static str,
    /// enum empty-string value (`None`: `""` falls through to invalid)
    pub empty: Option<&'static str>,
    /// enum keyword map: ascii-lowercased attribute value -> reflected value
    pub map: &'static [(&'static str, &'static str)],
    /// ulong-def minimum
    pub min: u32,
    /// ulong-def numeric default
    pub udefault: u32,
    /// url kind: absent attribute reads `document.URL` (`formAction`)
    pub fallback_doc: bool,
    /// null/undefined set removes the attribute instead of stringifying
    pub null_removes: bool,
    /// lowercase HTML tag names belonging to this concrete interface
    pub tags: &'static [&'static str],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WrapConv {
    None,
    Str,
    Nte,
}

#[derive(Clone, Copy)]
pub enum ConstGetterVal {
    Null,
    Str(&'static str),
}

#[derive(Clone, Copy)]
pub enum ReflectEntry {
    Reflect {
        member: &'static str,
        spec_idx: u16,
        force: bool,
        wrap: WrapConv,
    },
    TokenList {
        member: &'static str,
        attr: &'static str,
        supported: Option<&'static [&'static str]>,
    },
    ConstGetter {
        member: &'static str,
        val: ConstGetterVal,
        force: bool,
    },
    ImplGetter {
        member: &'static str,
        key: &'static str,
        force: bool,
    },
    ImplAccessor {
        member: &'static str,
        key: &'static str,
        force: bool,
        wrap: WrapConv,
        wrap_own: bool,
    },
    ImplMethod {
        member: &'static str,
        key: &'static str,
        arity: u8,
    },
    Delegate {
        member: &'static str,
        wrap: WrapConv,
        wrap_own: bool,
    },
    DelegateFn {
        member: &'static str,
        arity: u8,
    },
    Constant {
        member: &'static str,
        val: i32,
    },
}

#[derive(Clone, Copy)]
pub struct ReflectIfacePlan {
    pub iface: &'static str,
    pub entries: &'static [ReflectEntry],
    pub order: &'static [&'static str],
}

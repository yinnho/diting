//! Direct-indexed compile-time-foldable slot tables for the 96 hottest
//! `v8::Private` keys and 96 hottest internalized ASCII V8 property strings.
//!
//! When called from `#[inline(always)]` wrappers (`priv_get`, `priv_set`,
//! `priv_has`, `priv_delete`, `istr`, `prop_*`), LLVM constant-folds both
//! dispatchers on literal `&[u8]` slices to a single integer constant `Some(N)`,
//! eliminating all runtime hashing, `memcmp`, and V8 `StringTable::TryLookupKey`
//! traffic on hot DOM/Event/CSSOM/SVG/Canvas/Iframe paths.

use std::hash::Hasher;

#[derive(Default)]
pub(crate) struct FxByteHasher(u64);

impl Hasher for FxByteHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut h = self.0;
        while bytes.len() >= 8 {
            let w = u64::from_ne_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            h = (h.rotate_left(5) ^ w).wrapping_mul(K);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let w = u64::from(u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
            h = (h.rotate_left(5) ^ w).wrapping_mul(K);
            bytes = &bytes[4..];
        }
        for &b in bytes {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(K);
        }
        self.0 = h;
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        self.0 = (self.0.rotate_left(5) ^ (i as u64)).wrapping_mul(K);
    }
}

#[inline(always)]
pub(crate) fn priv_key_hash(name: &[u8]) -> u64 {
    let len = name.len();
    let tail = if len >= 8 {
        let off = len - 8;
        u64::from_ne_bytes([
            name[off],
            name[off + 1],
            name[off + 2],
            name[off + 3],
            name[off + 4],
            name[off + 5],
            name[off + 6],
            name[off + 7],
        ])
    } else if len >= 4 {
        let off = len - 4;
        u64::from(u32::from_ne_bytes([
            name[off],
            name[off + 1],
            name[off + 2],
            name[off + 3],
        ]))
    } else if len > 0 {
        u64::from(name[0]) | (u64::from(name[len - 1]) << 8)
    } else {
        0
    };
    let head = if len >= 12 {
        u64::from(u32::from_ne_bytes([name[7], name[8], name[9], name[10]]))
    } else if len >= 4 {
        u64::from(u32::from_ne_bytes([name[0], name[1], name[2], name[3]]))
    } else {
        0
    };
    let mid = if len >= 20 {
        u64::from(u32::from_ne_bytes([name[11], name[12], name[13], name[14]]))
    } else {
        0
    };
    (tail ^ head.rotate_left(17) ^ mid.rotate_left(33) ^ (len as u64))
        .wrapping_mul(0x517c_c1b7_2722_0a95)
}

pub(crate) const HOT_PRIV_KEY_COUNT: usize = 97;
pub(crate) const HOT_ISTR_COUNT: usize = 96;

#[inline(always)]
pub(crate) fn hot_priv_key_slot(name: &[u8]) -> Option<usize> {
    let len = name.len();
    if !(10..=28).contains(&len) || name[0] != b'd' {
        return None;
    }
    match len {
        10 => (name == b"diting#evx").then_some(26),
        11 => match name[6] {
            b'#' if name == b"diting#g:tz" => Some(15),
            b':' if name == b"diting:ains" => Some(63),
            _ => None,
        },
        12 => match name[7] {
            b'g' if name == b"diting#g:ops" => Some(2),
            b'e' if name == b"diting#ev-dp" => Some(27),
            b'x' if name == b"diting#xoLen" => Some(82),
            _ => None,
        },
        13 => match name[11] {
            b'n' if name == b"diting#g:lang" => Some(16),
            b'i' if name == b"diting#c2d_id" => Some(37),
            b's' if name == b"diting#c2d_st" => Some(38),
            b't' if name == b"diting#cs_ctx" => Some(50),
            _ => None,
        },
        14 => match name[9] {
            b'a' if name == b"diting#frameOn" => Some(32),
            b'_' if name == b"diting#ib_rgba" => Some(43),
            b'-' if name == b"diting#ev-ctor" => Some(76),
            b'h' if name == b"diting#s:htctx" => Some(89),
            b'g' if name == b"diting#svg_bag" => Some(90),
            _ => None,
        },
        15 => match name[11] {
            b'c' if name == b"diting#g:locale" => Some(17),
            b'm' if name == b"diting#iframeEl" => Some(18),
            b'r' if name == b"diting#et-order" => Some(30),
            b'f' if name == b"diting#c2d_font" => Some(39),
            b'a' if name == b"diting#c2d_attr" => Some(40),
            b'd' if name == b"diting#children" => Some(49),
            b'w' if name == b"diting#nl-owner" => Some(60),
            b'_' if name == b"diting#g:io_ctx" => Some(71),
            b'r' if name == b"diting#ev-proto" => Some(77),
            b'v' if name == b"diting#nativeFn" => Some(92),
            _ => None,
        },
        16 => match name[13] {
            b'd' if name == b"diting#owner_doc" => Some(3),
            b's' if name == b"diting#g:focused" => Some(5),
            b'W' if name == b"diting#iframeWin" => Some(19),
            b'D' if name == b"diting#iframeDoc" => Some(20),
            b'C' if name == b"diting#iframeCsp" => Some(21),
            b'e' if name == b"diting#ev-itdesc" => Some(28),
            b'e' if name == b"diting#incumbent" => Some(31),
            b'y' if name == b"diting#c2d_style" => Some(41),
            b'a' if name == b"diting#img_state" => Some(42),
            b'c' if name == b"diting#s:raf_ctx" => Some(47),
            b'U' if name == b"diting#iframeUrl" => Some(69),
            b'i' if name == b"diting#classList" => Some(75),
            b'l' if name == b"diting#lift_slot" => Some(88),
            b'L' if name == b"diting#iframeLoc" => Some(95),
            _ => None,
        },
        17 => match name[10] {
            b't' if name == b"diting#s:ptr_caps" => Some(34),
            b'n' if name == b"diting#trans_last" => Some(48),
            b's' if name == b"diting#g:cssNames" => Some(53),
            b'l' if name == b"diting#coll_store" => Some(56),
            b'o' if name == b"diting#s:coll_ctx" => Some(57),
            b'L' if name == b"diting#rawLiveVal" => Some(81),
            b't' if name == b"diting#s:attr_ctx" => Some(91),
            b'a' if name == b"diting#iframeName" => Some(94),
            _ => None,
        },
        18 => match name[11] {
            b'F' if name == b"diting#g:tiFocused" => Some(6),
            b'-' if name == b"diting#ctrl-labels" => Some(61),
            b'm' if name == b"diting#g:domNative" => Some(66),
            b'D' if name == b"diting#g:ceDefsMap" => Some(67),
            b'a' if name == b"diting#g:cdataNids" => Some(70),
            b'd' if name == b"diting#g:hide_list" => Some(83),
            b'c' if name == b"diting#g:rectAlloc" => Some(85),
            b'v' if name == b"diting#nativeAlias" => Some(93),
            _ => None,
        },
        19 => match name[12] {
            b'c' if name == b"diting#g:patchSlots" => Some(0),
            b'k' if name == b"diting#g:markNative" => Some(4),
            b'x' if name == b"diting#ev-ctx-itget" => Some(29),
            b'o' if name == b"diting#g:mkNodeList" => Some(46),
            b'A' if name == b"diting#g:dtlAllocFn" => Some(55),
            b'm' if name == b"diting#g:frameEvent" => Some(78),
            _ => None,
        },
        20 => match name[9] {
            b'c' if name == b"diting#g:clickTarget" => Some(7),
            b'm' if name == b"diting#dom-exception" => Some(33),
            b'm' if name == b"diting:timerBeltSlot" => Some(96),
            b'o' if name == b"diting:from_el_click" => Some(35),
            b'a' if name == b"diting#static-nl-len" => Some(44),
            b'd' if name == b"diting#g:domExcAlloc" => Some(58),
            b'i' if name == b"diting#anim_last_ins" => Some(62),
            _ => None,
        },
        21 => match name[11] {
            b'M' if name == b"diting#g:inMoveBefore" => Some(8),
            b'd' if name == b"diting#g:modalDialogs" => Some(11),
            b'l' if name == b"diting#d:fullscreenEl" => Some(12),
            b'u' if name == b"diting#g:touchEnabled" => Some(14),
            b'a' if name == b"diting#tt_cached_head" => Some(22),
            b'c' if name == b"diting#tt_script_text" => Some(24),
            b'C' if name == b"diting#g:mkCollection" => Some(59),
            b'p' if name == b"diting#g:inputNatives" => Some(79),
            b'm' if name == b"diting#g:dom_deferred" => Some(80),
            _ => None,
        },
        22 => match name[9] {
            b'h' if name == b"diting#g:hasForeignDoc" => Some(13),
            b'n' if name == b"diting#g:nextSpvTarget" => Some(25),
            b'a' if name == b"diting#static-nl-items" => Some(45),
            _ => None,
        },
        23 => match name[9] {
            b'n' if name == b"diting#s:native_sr_slot" => Some(1),
            b'o' if name == b"diting#g:openCloseables" => Some(10),
            b'_' if name == b"diting#cs_default_proto" => Some(52),
            b'r' if name == b"diting#g:renderBlockers" => Some(84),
            b'c' if name == b"diting#g:cssDeclAllocFn" => Some(86),
            _ => None,
        },
        24 => match name[11] {
            b't' if name == b"diting#g:activeNodeIters" => Some(9),
            b'c' if name == b"diting#tt_script_tainted" => Some(23),
            b'c' if name == b"diting#g:incumbentWindow" => Some(64),
            b'i' if name == b"diting:ev_dispatch_stack" => Some(36),
            b'h' if name == b"diting#cs_shared_handler" => Some(51),
            b'a' if name == b"diting#g:staticNlAllocFn" => Some(54),
            b'f' if name == b"diting#g:inflightIframes" => Some(68),
            b'o' if name == b"diting#g:slotChangeArmed" => Some(73),
            _ => None,
        },
        25 => (name == b"diting#g:writePendingHtml").then_some(72),
        26 => (name == b"diting#g:pendingSlotChange").then_some(74),
        27 => (name == b"diting#g:cssPageDeclAllocFn").then_some(87),
        28 => (name == b"diting#g:beforeEventListener").then_some(65),
        _ => None,
    }
}

#[inline(always)]
pub(crate) fn hot_istr_slot(bytes: &[u8]) -> Option<usize> {
    let len = bytes.len();
    if !(1..=15).contains(&len) {
        return None;
    }
    match len {
        1 => (bytes == b"h").then_some(57),
        2 => (bytes == b"id")
            .then_some(24)
            .or_else(|| (bytes == b"el").then_some(66)),
        3 => match bytes[0] {
            b'g' if bytes == b"get" => Some(4),
            b's' if bytes == b"set" => Some(6),
            b's' if bytes == b"src" => Some(22),
            b'U' if bytes == b"URL" => Some(32),
            b'r' if bytes == b"rec" => Some(44),
            b'u' if bytes == b"url" => Some(71),
            b'_' if bytes == b"_sc" => Some(72),
            _ => None,
        },
        4 => match bytes[0] {
            b't' if bytes == b"type" => Some(8),
            b'n' if bytes == b"name" => Some(9),
            b'b' if bytes == b"body" => Some(12),
            b'k' if bytes == b"kind" => Some(13),
            b'd' => match bytes[1] {
                b'a' if bytes == b"data" => Some(16),
                b'o' if bytes == b"done" => Some(30),
                _ => None,
            },
            b'h' if bytes == b"href" => Some(29),
            b'o' if bytes == b"open" => Some(36),
            b'm' if bytes == b"mode" => Some(37),
            b'a' if bytes == b"auto" => Some(40),
            b'l' if bytes == b"list" => Some(55),
            b'f' if bytes == b"font" => Some(87),
            b'c' if bytes == b"call" => Some(90),
            _ => None,
        },
        5 => match bytes[0] {
            b'v' if bytes == b"value" => Some(1),
            b'e' if bytes == b"error" => Some(15),
            b'o' if bytes == b"owner" => Some(18),
            b'E' if bytes == b"Event" => Some(25),
            b's' => match bytes[1] {
                b't' => match bytes[2] {
                    b'y' if bytes == b"style" => Some(42),
                    b'a' if bytes == b"stack" => Some(67),
                    _ => None,
                },
                _ => None,
            },
            b'r' if bytes == b"ready" => Some(45),
            b'p' if bytes == b"props" => Some(54),
            b'_' if bytes == b"_root" => Some(65),
            b'w' if bytes == b"width" => Some(73),
            b'c' if bytes == b"class" => Some(79),
            b'a' if bytes == b"apply" => Some(91),
            b'A' if bytes == b"Array" => Some(93),
            _ => None,
        },
        6 => match bytes[0] {
            b'l' => match bytes[1] {
                b'e' if bytes == b"length" => Some(2),
                b'o' if bytes == b"loaded" => Some(38),
                _ => None,
            },
            b's' => match bytes[1] {
                b't' => match bytes[2] {
                    b'a' if bytes == b"status" => Some(17),
                    b'r' if bytes == b"stream" => Some(33),
                    _ => None,
                },
                _ => None,
            },
            b'o' if bytes == b"origin" => Some(35),
            b'O' if bytes == b"Object" => Some(48),
            b'r' if bytes == b"reason" => Some(52),
            b'h' if bytes == b"height" => Some(74),
            b't' if bytes == b"target" => Some(80),
            b'S' if bytes == b"Symbol" => Some(95),
            _ => None,
        },
        7 => match bytes[0] {
            b'R' if bytes == b"Reflect" => Some(27),
            b'r' if bytes == b"resolve" => Some(34),
            b's' if bytes == b"started" => Some(43),
            b'a' if bytes == b"aborted" => Some(50),
            b'h' if bytes == b"headers" => Some(56),
            b'P' if bytes == b"Promise" => Some(59),
            b't' if bytes == b"tagName" => Some(62),
            b'b' => match bytes[1] {
                b'a' if bytes == b"baseURI" => Some(64),
                b'u' if bytes == b"bubbles" => Some(82),
                _ => None,
            },
            _ => None,
        },
        8 => match bytes[0] {
            b'd' if bytes == b"document" => Some(3),
            b'n' if bytes == b"nodeType" => Some(5),
            b'l' if bytes == b"location" => Some(21),
            b'w' if bytes == b"writable" => Some(31),
            b'o' if bytes == b"override" => Some(47),
            b'c' => match bytes[1] {
                b'h' if bytes == b"children" => Some(75),
                b'o' if bytes == b"composed" => Some(84),
                _ => None,
            },
            b't' if bytes == b"toString" => Some(92),
            b'F' if bytes == b"Function" => Some(94),
            _ => None,
        },
        9 => match bytes[0] {
            b'p' if bytes == b"prototype" => Some(0),
            b'l' => match bytes[1] {
                b'o' if bytes == b"localName" => Some(11),
                b'i' if bytes == b"lineWidth" => Some(89),
                _ => None,
            },
            b'c' => match bytes[1] {
                b'o' if bytes == b"composite" => Some(39),
                b'l' if bytes == b"className" => Some(78),
                _ => None,
            },
            b'_' if bytes == b"_ownerDoc" => Some(41),
            b'f' if bytes == b"fillStyle" => Some(85),
            _ => None,
        },
        10 => match bytes[0] {
            b'p' if bytes == b"parentNode" => Some(10),
            b'e' if bytes == b"enumerable" => Some(14),
            b's' if bytes == b"setTimeout" => Some(51),
            b'r' if bytes == b"readyState" => Some(53),
            b'c' => match bytes[1] {
                b'h' if bytes == b"childNodes" => Some(58),
                b'a' if bytes == b"cancelable" => Some(83),
                _ => None,
            },
            b'f' if bytes == b"firstChild" => Some(76),
            _ => None,
        },
        11 => match bytes[0] {
            b'c' if bytes == b"constructor" => Some(20),
            b'i' if bytes == b"isConnected" => Some(49),
            b'p' if bytes == b"performance" => Some(61),
            b'd' if bytes == b"defaultView" => Some(63),
            b'E' if bytes == b"EventTarget" => Some(69),
            b't' if bytes == b"textContent" => Some(70),
            b'n' if bytes == b"nextSibling" => Some(77),
            b's' if bytes == b"strokeStyle" => Some(86),
            b'g' if bytes == b"globalAlpha" => Some(88),
            _ => None,
        },
        12 => match bytes[0] {
            b'c' if bytes == b"configurable" => Some(7),
            b'g' if bytes == b"getAttribute" => Some(19),
            b's' if bytes == b"setAttribute" => Some(26),
            b'n' if bytes == b"namespaceURI" => Some(28),
            b'o' if bytes == b"ownerElement" => Some(46),
            b'D' if bytes == b"DOMException" => Some(68),
            _ => None,
        },
        13 => match bytes[0] {
            b'o' if bytes == b"ownerDocument" => Some(23),
            b'c' if bytes == b"currentTarget" => Some(81),
            _ => None,
        },
        15 => (bytes == b"documentElement").then_some(60),
        _ => None,
    }
}

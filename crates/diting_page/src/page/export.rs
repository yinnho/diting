//! Rendered-DOM export on `Page`: bridges JS-owned `<iframe>` subdocument
//! links and `document.baseURI` into `DomTree::export_html`.

use std::collections::HashMap;

use diting_dom::{DomExportOptions, EmbeddedDoc, EmbeddedDocProvider, NodeId};

use super::Page;

#[derive(Debug, Clone)]
pub struct ExportedDom {
    pub html: String,
    pub base_url: String,
    pub truncated: bool,
    pub inlined_frames: usize,
}

struct FrameMapProvider(HashMap<NodeId, EmbeddedDoc>);

impl EmbeddedDocProvider for FrameMapProvider {
    fn iframe_document(&self, iframe_node: NodeId) -> Option<EmbeddedDoc> {
        self.0.get(&iframe_node).cloned()
    }
}

impl Page {
    pub(super) fn collect_frame_map_and_base(
        &mut self,
        with_frames: bool,
    ) -> (String, HashMap<NodeId, EmbeddedDoc>) {
        let fallback_url = self
            .url
            .as_ref()
            .map(|u| u.as_str().to_string())
            .unwrap_or_default();

        if let Some(js) = self.js.as_mut() {
            let (base_opt, raw_frames) = js.collect_frame_map_and_base(with_frames);
            let base = base_opt
                .filter(|s| !s.is_empty() && s != "about:blank")
                .unwrap_or_else(|| fallback_url.clone());
            let mut map = HashMap::new();
            if with_frames {
                for (fnid, dnid, cbase) in raw_frames {
                    map.insert(
                        NodeId(fnid),
                        EmbeddedDoc {
                            doc_node: NodeId(dnid),
                            base_url: cbase,
                        },
                    );
                }
            }
            return (base, map);
        }
        (fallback_url, HashMap::new())
    }

    /// Export the live rendered DOM (with optional Shadow DOM flattening,
    /// `<slot>` projection, and loaded `<iframe>` inlining).
    pub fn export_rendered_dom(&mut self, opts: &DomExportOptions) -> ExportedDom {
        let (base_url, frame_map) = self.collect_frame_map_and_base(opts.with_frames);

        let provider = FrameMapProvider(frame_map);
        let provider_ref: Option<&dyn EmbeddedDocProvider> = if opts.with_frames {
            Some(&provider)
        } else {
            None
        };

        let exported = self.with_dom(|dom| dom.export_html(dom.document(), opts, provider_ref));
        match exported {
            Some(res) => ExportedDom {
                html: res.html,
                base_url,
                truncated: res.truncated,
                inlined_frames: res.inlined_frames,
            },
            None => ExportedDom {
                html: String::new(),
                base_url,
                truncated: false,
                inlined_frames: 0,
            },
        }
    }
}

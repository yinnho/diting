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

/// Collects `(iframe_nid, child_doc_nid, child_base_url)` for all loaded
/// iframes/frames (including nested frames and Shadow DOM hosts, BFS-capped)
/// plus the root `baseURI`.
const FRAME_MAP_PROBE: &str = r#"(function(){
function collectFrames(root){
  var out=[],rq=[root],seenRoots=new Set();
  while(rq.length&&seenRoots.size<128){
    var r=rq.shift();
    if(!r||!r.querySelectorAll||seenRoots.has(r))continue;
    seenRoots.add(r);
    try{
      var fs=r.querySelectorAll('iframe, frame');
      for(var i=0;i<fs.length;i++)out.push(fs[i]);
      var all=r.querySelectorAll('*');
      for(var j=0;j<all.length&&j<4000;j++){
        var sr=all[j]._shadowRoot||all[j].shadowRoot;
        if(sr&&!seenRoots.has(sr))rq.push(sr);
      }
    }catch(e){}
  }
  return out;
}
var base=(document.baseURI||location.href||'');
var frames=[],seen=new Set(),q=[[document,base,0]];
while(q.length&&frames.length<64){
  var cur=q.shift(),doc=cur[0],pbase=cur[1],depth=cur[2];
  if(!doc||seen.has(doc)||depth>4)continue;
  seen.add(doc);
  var ifs=collectFrames(doc);
  for(var i=0;i<ifs.length&&frames.length<64;i++){
    var f=ifs[i],fnid=f._nid;
    if(!fnid)continue;
    var cd=null;try{cd=f._iframeDoc;}catch(e){}
    if(!cd||seen.has(cd))continue;
    var dnid=cd._nid||(cd._root&&cd._root._nid)||(cd.documentElement&&cd.documentElement._nid)||0;
    if(!dnid)continue;
    var cbase='';
    try{cbase=cd.baseURI||cd._url||cd.URL||'';}catch(e){}
    if(!cbase||cbase==='about:blank'||cbase==='about:srcdoc'){
      var src=(f.getAttribute('src')||'').trim();
      if(src&&src!=='about:blank'){try{cbase=new URL(src,pbase).href;}catch(e){cbase=pbase;}}
      else cbase=pbase;
    }
    frames.push([fnid,dnid,cbase]);
    q.push([cd,cbase,depth+1]);
  }
}
return JSON.stringify({base:base,frames:frames});
})()"#;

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
            if let Ok(val) = js.evaluate(FRAME_MAP_PROBE) {
                if let Some(raw) = val.as_str() {
                    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw) {
                        let base = parsed
                            .get("base")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty() && *s != "about:blank")
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| fallback_url.clone());
                        let mut map = HashMap::new();
                        if with_frames {
                            if let Some(arr) = parsed.get("frames").and_then(|v| v.as_array()) {
                                for item in arr {
                                    let Some(pair) = item.as_array() else {
                                        continue;
                                    };
                                    if pair.len() < 3 {
                                        continue;
                                    }
                                    let (Some(fnid), Some(dnid), Some(cbase)) =
                                        (pair[0].as_u64(), pair[1].as_u64(), pair[2].as_str())
                                    else {
                                        continue;
                                    };
                                    if let (Ok(f32_id), Ok(d32_id)) =
                                        (u32::try_from(fnid), u32::try_from(dnid))
                                    {
                                        map.insert(
                                            NodeId(f32_id),
                                            EmbeddedDoc {
                                                doc_node: NodeId(d32_id),
                                                base_url: cbase.to_string(),
                                            },
                                        );
                                    }
                                }
                            }
                        }
                        return (base, map);
                    }
                }
            }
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

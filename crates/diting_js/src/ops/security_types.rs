//! Typed V8 argument decoders and reply encoders for [`super::security_ops`],
//! eliminating all `serde_json` round-trips across CSP / SRI / Reporting ops.

use std::collections::HashMap;

use diting_runtime::op_glue::{
    to_string, v8_obj_get_bool, v8_obj_get_map, v8_obj_get_str, v8_obj_get_u64, v8_set_bool,
    v8_set_f64, v8_set_str, v8_set_u32, v8_set_val, v8_str_array, v8_str_map_obj, EncodeError,
    FromV8Arg, ToV8Object,
};
use diting_runtime::AsyncV8Value;

use crate::security::QueuedCspViolation;

pub(super) struct CspSerializedObj {
    pub csp: String,
    pub csp_ro: String,
    pub ep: String,
    pub rt: String,
}

impl ToV8Object for CspSerializedObj {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let obj = v8::Object::new(scope);
        v8_set_str(scope, obj, "csp", &self.csp);
        v8_set_str(scope, obj, "cspRo", &self.csp_ro);
        v8_set_str(scope, obj, "ep", &self.ep);
        v8_set_str(scope, obj, "rt", &self.rt);
        Ok(obj.into())
    }
}

pub(super) struct CspViolationObj(pub QueuedCspViolation);

impl ToV8Object for CspViolationObj {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let v = self.0;
        let obj = v8::Object::new(scope);
        v8_set_str(scope, obj, "documentURI", &v.document_uri);
        v8_set_str(scope, obj, "referrer", &v.referrer);
        v8_set_str(scope, obj, "blockedURI", &v.blocked_uri);
        v8_set_str(scope, obj, "violatedDirective", &v.violated_directive);
        v8_set_str(scope, obj, "effectiveDirective", &v.effective_directive);
        v8_set_str(scope, obj, "originalPolicy", &v.original_policy);
        v8_set_str(scope, obj, "disposition", v.disposition);
        v8_set_u32(scope, obj, "statusCode", u32::from(v.status_code));
        v8_set_str(scope, obj, "sourceFile", &v.source_file);
        v8_set_u32(scope, obj, "lineNumber", v.line_number);
        v8_set_u32(scope, obj, "columnNumber", v.column_number);
        v8_set_str(scope, obj, "sample", &v.sample);
        v8_set_str(scope, obj, "urlHash", &v.url_hash);
        v8_set_str(scope, obj, "evalHash", &v.eval_hash);
        let uris = v8_str_array(scope, &v.report_uris);
        v8_set_val(scope, obj, "reportUris", uris.into());
        v8_set_str(scope, obj, "reportTo", v.report_to.as_deref().unwrap_or(""));
        v8_set_str(scope, obj, "reportingEndpoints", &v.reporting_endpoints);
        v8_set_str(scope, obj, "reportToHeader", &v.report_to_header);
        Ok(obj.into())
    }
}

pub(super) struct CspPolicyViolationItem {
    pub effective_directive: String,
    pub violated_directive: String,
    pub original_policy: String,
    pub blocked_uri: Option<String>,
    pub sample: Option<String>,
    pub url_hash: Option<String>,
    pub eval_hash: Option<String>,
    pub source_file: Option<String>,
    pub line_number: Option<u32>,
    pub column_number: Option<u32>,
    pub report_to: String,
    pub report_uris: Vec<String>,
}

impl ToV8Object for CspPolicyViolationItem {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let obj = v8::Object::new(scope);
        v8_set_str(scope, obj, "effectiveDirective", &self.effective_directive);
        v8_set_str(scope, obj, "violatedDirective", &self.violated_directive);
        v8_set_str(scope, obj, "originalPolicy", &self.original_policy);
        if let Some(s) = &self.blocked_uri {
            v8_set_str(scope, obj, "blockedURI", s);
        }
        if let Some(s) = &self.sample {
            v8_set_str(scope, obj, "sample", s);
        }
        if let Some(s) = &self.url_hash {
            v8_set_str(scope, obj, "urlHash", s);
        }
        if let Some(s) = &self.eval_hash {
            v8_set_str(scope, obj, "evalHash", s);
        }
        if let Some(s) = &self.source_file {
            v8_set_str(scope, obj, "sourceFile", s);
        }
        if let Some(n) = self.line_number {
            v8_set_u32(scope, obj, "lineNumber", n);
        }
        if let Some(n) = self.column_number {
            v8_set_u32(scope, obj, "columnNumber", n);
        }
        v8_set_str(scope, obj, "reportTo", &self.report_to);
        let uris = v8_str_array(scope, &self.report_uris);
        v8_set_val(scope, obj, "reportUris", uris.into());
        Ok(obj.into())
    }
}

pub(super) struct PolicyCheckObj {
    pub headers: HashMap<String, String>,
    pub body_base64: String,
    pub body: String,
    pub status: u16,
    pub url: String,
    pub integrity: String,
    pub is_cors_or_same_origin: bool,
    pub parent_req: String,
    pub child_attr: String,
    pub target_url: String,
    pub enforce: String,
    pub report_only: String,
    pub dest: String,
    pub has_cors: bool,
}

pub(super) enum PolicyCheckInput {
    Str(String),
    Obj(Box<PolicyCheckObj>),
}

impl FromV8Arg for PolicyCheckInput {
    fn from_v8_arg(scope: &mut v8::PinScope<'_, '_>, val: v8::Local<'_, v8::Value>) -> Self {
        if val.is_object() && !val.is_null_or_undefined() {
            if let Ok(obj) = v8::Local::<v8::Object>::try_from(val) {
                let raw_hdrs = v8_obj_get_map(scope, obj, "headers");
                let mut headers = HashMap::with_capacity(raw_hdrs.len());
                for (k, v) in raw_hdrs {
                    headers.insert(k.to_ascii_lowercase(), v);
                }
                return Self::Obj(Box::new(PolicyCheckObj {
                    headers,
                    body_base64: v8_obj_get_str(scope, obj, "bodyBase64"),
                    body: v8_obj_get_str(scope, obj, "body"),
                    status: v8_obj_get_u64(scope, obj, "status").unwrap_or(200) as u16,
                    url: v8_obj_get_str(scope, obj, "url"),
                    integrity: v8_obj_get_str(scope, obj, "integrity"),
                    is_cors_or_same_origin: v8_obj_get_bool(scope, obj, "isCorsOrSameOrigin")
                        .unwrap_or(true),
                    parent_req: v8_obj_get_str(scope, obj, "parentReq"),
                    child_attr: v8_obj_get_str(scope, obj, "childAttr"),
                    target_url: v8_obj_get_str(scope, obj, "targetUrl"),
                    enforce: v8_obj_get_str(scope, obj, "enforce"),
                    report_only: v8_obj_get_str(scope, obj, "reportOnly"),
                    dest: v8_obj_get_str(scope, obj, "dest"),
                    has_cors: v8_obj_get_bool(scope, obj, "hasCors").unwrap_or(false),
                }));
            }
        }
        Self::Str(to_string(scope, &val))
    }
}

pub(super) enum CspPolicyReply {
    Empty,
    Str(String),
    IntegrityPolicy {
        blocked: bool,
        enf_violated: bool,
        ro_violated: bool,
        enf_endpoints: Vec<String>,
        ro_endpoints: Vec<String>,
    },
    Violations(Vec<CspPolicyViolationItem>),
}

impl ToV8Object for CspPolicyReply {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        match self {
            Self::Empty => Ok(v8::String::empty(scope).into()),
            Self::Str(s) => v8::String::new(scope, &s)
                .map(Into::into)
                .ok_or(EncodeError("failed to allocate V8 string")),
            Self::IntegrityPolicy {
                blocked,
                enf_violated,
                ro_violated,
                enf_endpoints,
                ro_endpoints,
            } => {
                let obj = v8::Object::new(scope);
                v8_set_bool(scope, obj, "blocked", blocked);
                v8_set_bool(scope, obj, "enfViolated", enf_violated);
                v8_set_bool(scope, obj, "roViolated", ro_violated);
                let ee = v8_str_array(scope, &enf_endpoints);
                let re = v8_str_array(scope, &ro_endpoints);
                v8_set_val(scope, obj, "enfEndpoints", ee.into());
                v8_set_val(scope, obj, "roEndpoints", re.into());
                Ok(obj.into())
            }
            Self::Violations(items) => items.to_v8_object(scope),
        }
    }
}

pub(super) struct ReportHashObj {
    pub url: String,
    pub is_opaque: bool,
    pub body_base64: String,
    pub body: String,
}

pub(super) enum DocRoTargetInput {
    Str(String),
    Obj(ReportHashObj),
}

impl FromV8Arg for DocRoTargetInput {
    fn from_v8_arg(scope: &mut v8::PinScope<'_, '_>, val: v8::Local<'_, v8::Value>) -> Self {
        if val.is_object() && !val.is_null_or_undefined() {
            if let Ok(obj) = v8::Local::<v8::Object>::try_from(val) {
                return Self::Obj(ReportHashObj {
                    url: v8_obj_get_str(scope, obj, "url"),
                    is_opaque: v8_obj_get_bool(scope, obj, "isOpaque").unwrap_or(false),
                    body_base64: v8_obj_get_str(scope, obj, "bodyBase64"),
                    body: v8_obj_get_str(scope, obj, "body"),
                });
            }
        }
        Self::Str(to_string(scope, &val))
    }
}

pub(super) struct ReportHashPost {
    pub endpoint: String,
    pub doc_url: String,
    pub subresource_url: String,
    pub hash: String,
}

impl ToV8Object for ReportHashPost {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let obj = v8::Object::new(scope);
        v8_set_str(scope, obj, "endpoint", &self.endpoint);
        v8_set_str(scope, obj, "docUrl", &self.doc_url);
        v8_set_str(scope, obj, "subresourceUrl", &self.subresource_url);
        v8_set_str(scope, obj, "hash", &self.hash);
        Ok(obj.into())
    }
}

pub(super) struct ServerTimingEntry {
    pub name: String,
    pub duration: f64,
    pub description: String,
}

impl ToV8Object for ServerTimingEntry {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let obj = v8::Object::new(scope);
        v8_set_str(scope, obj, "name", &self.name);
        v8_set_f64(scope, obj, "duration", self.duration);
        v8_set_str(scope, obj, "description", &self.description);
        Ok(obj.into())
    }
}

pub(super) enum CspDocRoReply {
    Empty,
    Str(String),
    IntegrityPolicy {
        enforce: String,
        report_only: String,
        ep: String,
        rt: String,
        doc_url: String,
    },
    ReportHashPosts(Vec<ReportHashPost>),
    ServerTiming(Vec<ServerTimingEntry>),
    DocRoViolations {
        doc_url: String,
        reporting_endpoints: String,
        report_to: String,
        violations: Vec<CspPolicyViolationItem>,
    },
}

impl ToV8Object for CspDocRoReply {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        match self {
            Self::Empty => Ok(v8::String::empty(scope).into()),
            Self::Str(s) => v8::String::new(scope, &s)
                .map(Into::into)
                .ok_or(EncodeError("failed to allocate V8 string")),
            Self::IntegrityPolicy {
                enforce,
                report_only,
                ep,
                rt,
                doc_url,
            } => {
                let obj = v8::Object::new(scope);
                v8_set_str(scope, obj, "enforce", &enforce);
                v8_set_str(scope, obj, "reportOnly", &report_only);
                v8_set_str(scope, obj, "ep", &ep);
                v8_set_str(scope, obj, "rt", &rt);
                v8_set_str(scope, obj, "docUrl", &doc_url);
                Ok(obj.into())
            }
            Self::ReportHashPosts(posts) => posts.to_v8_object(scope),
            Self::ServerTiming(entries) => entries.to_v8_object(scope),
            Self::DocRoViolations {
                doc_url,
                reporting_endpoints,
                report_to,
                violations,
            } => {
                let obj = v8::Object::new(scope);
                v8_set_str(scope, obj, "docUrl", &doc_url);
                v8_set_str(scope, obj, "reportingEndpoints", &reporting_endpoints);
                v8_set_str(scope, obj, "reportTo", &report_to);
                let vs = violations.to_v8_object(scope)?;
                v8_set_val(scope, obj, "violations", vs);
                Ok(obj.into())
            }
        }
    }
}

pub(super) struct CspFetchReply {
    pub ok: bool,
    pub csp_blocked: bool,
    pub status: u16,
    pub url: String,
    pub content_type: String,
    pub body_base64: String,
    pub headers: HashMap<String, String>,
    pub error: String,
}

impl AsyncV8Value for CspFetchReply {
    fn to_v8<'a, 'i>(&self, scope: &mut v8::PinScope<'a, 'i>) -> v8::Local<'a, v8::Value> {
        let obj = v8::Object::new(scope);
        v8_set_bool(scope, obj, "ok", self.ok);
        v8_set_bool(scope, obj, "cspBlocked", self.csp_blocked);
        v8_set_u32(scope, obj, "status", u32::from(self.status));
        v8_set_str(scope, obj, "url", &self.url);
        v8_set_str(scope, obj, "contentType", &self.content_type);
        v8_set_str(scope, obj, "bodyBase64", &self.body_base64);
        let hdrs = v8_str_map_obj(scope, &self.headers);
        v8_set_val(scope, obj, "headers", hdrs.into());
        v8_set_str(scope, obj, "error", &self.error);
        obj.into()
    }
}

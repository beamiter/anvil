//! Scoped, bounded verification of sealed report bytes and retained report catalogs.
//! Partial and failed page sequences never expose a completed result.
use companion_protocol::{ContextRef, Reply};
use std::io;

const REPORT_LIMIT: usize = 512 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PageState {
    Collecting,
    Complete,
    Failed,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct ReportCatalog {
    pub context: ContextRef,
    pub catalog_digest: String,
    pub reports: Vec<companion_protocol::RetainedPlanReportEntry>,
}

pub fn report_digest_valid(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub struct ReportBuffer {
    plan: String,
    context: ContextRef,
    digest: Option<String>,
    bytes: Vec<u8>,
    state: PageState,
}
impl ReportBuffer {
    pub fn new(plan_id: String, context: ContextRef, digest: Option<String>) -> Self {
        Self {
            plan: plan_id,
            context,
            digest,
            bytes: Vec::new(),
            state: PageState::Collecting,
        }
    }

    /// Return bytes only after every page, the full digest and JSON are verified.
    pub fn bytes(&self) -> Option<&[u8]> {
        (self.state == PageState::Complete).then_some(self.bytes.as_slice())
    }

    pub fn report_digest(&self) -> Option<&str> {
        self.bytes()?;
        self.digest.as_deref()
    }

    pub fn request(&self) -> companion_protocol::Request {
        companion_protocol::Request::PlanReportRead {
            context: self.context.clone(),
            plan_id: self.plan.clone(),
            offset: self.bytes.len() as u32,
            report_digest: self.digest.clone(),
        }
    }
    pub fn page(&mut self, reply: Reply) -> io::Result<bool> {
        if self.state != PageState::Collecting {
            self.state = PageState::Failed;
            return Err(io::Error::other("plan report page sequence is finished"));
        }
        let result = self.accept_page(reply);
        self.state = match &result {
            Ok(true) => PageState::Complete,
            Ok(false) => PageState::Collecting,
            Err(_) => PageState::Failed,
        };
        result
    }

    fn accept_page(&mut self, reply: Reply) -> io::Result<bool> {
        let Reply::PlanReportPage {
            plan_id,
            context,
            digest,
            offset,
            data,
            next_offset,
        } = reply
        else {
            return Err(io::Error::other("expected a plan report page"));
        };
        let end = self
            .bytes
            .len()
            .checked_add(data.len())
            .ok_or_else(|| io::Error::other("report too large"))?;
        if !companion_protocol::identifier(&self.plan)
            || !companion_protocol::valid_context(&self.context)
            || plan_id != self.plan
            || context != self.context
            || offset as usize != self.bytes.len()
            || !report_digest_valid(&digest)
            || self.digest.as_ref().is_some_and(|pinned| pinned != &digest)
            || data.is_empty()
            || end > REPORT_LIMIT
            || next_offset.is_some_and(|next| next as usize != end || end >= REPORT_LIMIT)
        {
            return Err(io::Error::other(
                "plan report identity, digest, size or cursor mismatch",
            ));
        }
        self.digest = Some(digest);
        self.bytes.extend_from_slice(data.as_bytes());
        if next_offset.is_some() {
            return Ok(false);
        }
        use sha2::{Digest, Sha256};
        if format!("{:x}", Sha256::digest(&self.bytes))
            != *self.digest.as_ref().expect("validated page digest")
        {
            return Err(io::Error::other("plan report content digest mismatch"));
        }
        companion_protocol::strict_json::parse(&self.bytes)
            .map_err(|_| io::Error::other("invalid plan report JSON"))?;
        let text = std::str::from_utf8(&self.bytes).map_err(io::Error::other)?;
        if text.chars().any(|c| {
            c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        }) {
            return Err(io::Error::other(
                "plan report is not terminal-safe compact JSON",
            ));
        }
        Ok(true)
    }
}

pub struct ReportCatalogBuffer {
    context: ContextRef,
    digest: Option<String>,
    reports: Vec<companion_protocol::RetainedPlanReportEntry>,
    state: PageState,
}

impl ReportCatalogBuffer {
    pub fn new(context: ContextRef) -> Self {
        Self {
            context,
            digest: None,
            reports: Vec::new(),
            state: PageState::Collecting,
        }
    }

    /// Return a catalog only after its entire scoped page sequence is verified.
    pub fn into_catalog(self) -> Option<ReportCatalog> {
        if self.state != PageState::Complete {
            return None;
        }
        Some(ReportCatalog {
            context: self.context,
            catalog_digest: self.digest?,
            reports: self.reports,
        })
    }

    pub fn request(&self) -> companion_protocol::Request {
        companion_protocol::Request::PlanReportCatalog {
            context: self.context.clone(),
            offset: self.reports.len() as u32,
            catalog_digest: self.digest.clone(),
        }
    }

    pub fn page(&mut self, reply: Reply) -> io::Result<bool> {
        if self.state != PageState::Collecting {
            self.state = PageState::Failed;
            return Err(io::Error::other(
                "retained report catalog page sequence is finished",
            ));
        }
        let result = self.accept_page(reply);
        self.state = match &result {
            Ok(true) => PageState::Complete,
            Ok(false) => PageState::Collecting,
            Err(_) => PageState::Failed,
        };
        result
    }

    fn accept_page(&mut self, reply: Reply) -> io::Result<bool> {
        let Reply::PlanReportCatalogPage {
            context,
            offset,
            catalog_digest,
            reports,
            next_offset,
        } = reply
        else {
            return Err(io::Error::other(
                "expected a retained plan report catalog page",
            ));
        };
        let end = self.reports.len() + reports.len();
        let mut previous = self.reports.last().map(|entry| entry.plan_id.as_str());
        for entry in &reports {
            if !companion_protocol::identifier(&entry.plan_id)
                || !report_digest_valid(&entry.report_digest)
                || entry.available != entry.label.is_some()
                || entry.label.as_ref().is_some_and(|label| {
                    label.trim().is_empty()
                        || label.chars().count() > 120
                        || label.chars().any(char::is_control)
                })
                || previous.is_some_and(|id| id >= entry.plan_id.as_str())
            {
                return Err(io::Error::other(
                    "invalid or unordered retained report entry",
                ));
            }
            previous = Some(&entry.plan_id);
        }
        if !companion_protocol::valid_context(&self.context)
            || context != self.context
            || offset as usize != self.reports.len()
            || !report_digest_valid(&catalog_digest)
            || self
                .digest
                .as_ref()
                .is_some_and(|pinned| pinned != &catalog_digest)
            || reports.len() > companion_protocol::RETAINED_PLAN_REPORTS_PAGE_SIZE
            || end > companion_protocol::MAX_RETAINED_PLAN_REPORTS
            || (reports.is_empty() && offset != 0)
            || next_offset.is_some_and(|next| {
                next as usize != end
                    || reports.len() != companion_protocol::RETAINED_PLAN_REPORTS_PAGE_SIZE
                    || end >= companion_protocol::MAX_RETAINED_PLAN_REPORTS
            })
        {
            return Err(io::Error::other(
                "retained report catalog context, digest or cursor mismatch",
            ));
        }
        self.digest = Some(catalog_digest);
        self.reports.extend(reports);
        Ok(next_offset.is_none())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    fn buffer() -> ReportBuffer {
        ReportBuffer {
            plan: "plan-1".into(),
            context: ContextRef {
                host_id: "host".into(),
                pane_id: "pane".into(),
                task_id: None,
                project_id: Some("project".into()),
                revision: 1,
            },
            digest: None,
            bytes: Vec::new(),
            state: PageState::Collecting,
        }
    }
    fn page(
        buffer: &ReportBuffer,
        whole: &str,
        offset: u32,
        data: &str,
        next_offset: Option<u32>,
    ) -> Reply {
        Reply::PlanReportPage {
            plan_id: buffer.plan.clone(),
            context: buffer.context.clone(),
            digest: format!("{:x}", Sha256::digest(whole.as_bytes())),
            offset,
            data: data.into(),
            next_offset,
        }
    }
    fn catalog_buffer() -> ReportCatalogBuffer {
        ReportCatalogBuffer {
            context: buffer().context,
            digest: None,
            reports: Vec::new(),
            state: PageState::Collecting,
        }
    }

    fn catalog_page(
        context: ContextRef,
        offset: u32,
        count: u32,
        next_offset: Option<u32>,
    ) -> Reply {
        Reply::PlanReportCatalogPage {
            context,
            offset,
            catalog_digest: "a".repeat(64),
            reports: (offset..offset + count)
                .map(|index| companion_protocol::RetainedPlanReportEntry {
                    plan_id: format!("plan-{index:03}"),
                    report_digest: "b".repeat(64),
                    label: Some(format!("Report {index}")),
                    available: true,
                })
                .collect(),
            next_offset,
        }
    }

    #[test]
    fn retained_report_catalog_collects_exact_bounded_pages_and_unavailable_rows() {
        let mut catalog = catalog_buffer();
        let first = catalog_page(catalog.context.clone(), 0, 8, Some(8));
        assert!(!catalog.page(first).unwrap());
        assert!(matches!(
            catalog.request(),
            companion_protocol::Request::PlanReportCatalog {
                offset: 8,
                catalog_digest: Some(_),
                ..
            }
        ));
        let mut final_page = catalog_page(catalog.context.clone(), 8, 1, None);
        if let Reply::PlanReportCatalogPage { reports, .. } = &mut final_page {
            reports[0].available = false;
            reports[0].label = None;
        }
        assert!(catalog.page(final_page).unwrap());
        assert_eq!(catalog.reports.len(), 9);
        let mut empty = catalog_buffer();
        assert!(empty
            .page(catalog_page(empty.context.clone(), 0, 0, None))
            .unwrap());
    }

    #[test]
    fn retained_report_catalog_rejects_stale_scope_digest_order_and_cursor() {
        for kind in 0..10 {
            let mut catalog = catalog_buffer();
            let mut page = catalog_page(catalog.context.clone(), 0, 8, Some(8));
            if let Reply::PlanReportCatalogPage {
                context,
                offset,
                catalog_digest,
                reports,
                next_offset,
            } = &mut page
            {
                match kind {
                    0 => context.revision += 1,
                    1 => *offset = 8,
                    2 => *catalog_digest = "A".repeat(64),
                    3 => reports[1].plan_id = reports[0].plan_id.clone(),
                    4 => reports[0].report_digest.clear(),
                    5 => *next_offset = Some(7),
                    6 => reports[0].label = None,
                    7 => reports[0].label = Some("x".repeat(121)),
                    8 => reports[0].label = Some("unsafe\nlabel".into()),
                    _ => reports.clear(),
                }
            }
            assert!(catalog.page(page).is_err(), "case {kind}");
            assert!(catalog.reports.is_empty());
        }
        let mut catalog = catalog_buffer();
        assert!(!catalog
            .page(catalog_page(catalog.context.clone(), 0, 8, Some(8)))
            .unwrap());
        let mut stale = catalog_page(catalog.context.clone(), 8, 1, None);
        if let Reply::PlanReportCatalogPage { catalog_digest, .. } = &mut stale {
            *catalog_digest = "c".repeat(64);
        }
        assert!(catalog.page(stale).is_err());
        assert_eq!(catalog.reports.len(), 8);
    }

    #[test]
    fn verified_report_uses_byte_offsets_and_preserves_json_bytes() {
        let mut b = buffer();
        let json = "{\"result\":\"验证\"}";
        let split = json.find('验').unwrap() + "验".len();
        assert!(b.bytes().is_none());
        assert!(!b
            .page(page(&b, json, 0, &json[..split], Some(split as u32)))
            .unwrap());
        assert!(b.bytes().is_none());
        assert!(
            matches!(b.request(),companion_protocol::Request::PlanReportRead{offset,report_digest:Some(_),..} if offset==split as u32)
        );
        assert!(b
            .page(page(&b, json, split as u32, &json[split..], None))
            .unwrap());
        assert_eq!(b.bytes(), Some(json.as_bytes()));
    }

    #[test]
    fn report_bytes_stay_withheld_after_failure_and_post_completion_pages() {
        let json = "{\"ok\":true}";
        let context = buffer().context;
        let digest = format!("{:x}", Sha256::digest(json));
        let mut complete = ReportBuffer::new("plan-1".into(), context.clone(), Some(digest));
        let reply = page(&complete, json, 0, json, None);
        assert!(complete.page(reply.clone()).unwrap());
        assert_eq!(complete.bytes(), Some(json.as_bytes()));
        assert!(complete.page(reply).is_err());
        assert!(complete.bytes().is_none());

        let mut failed = ReportBuffer::new("plan-1".into(), context, None);
        let mut bad = page(&failed, json, 0, json, None);
        if let Reply::PlanReportPage { digest, .. } = &mut bad {
            *digest = "a".repeat(64);
        }
        assert!(failed.page(bad).is_err());
        assert!(failed.bytes().is_none());
        assert!(failed.page(page(&failed, json, 0, json, None)).is_err());
        assert!(failed.bytes().is_none());
    }

    #[test]
    fn only_complete_catalogs_are_exposed_and_finished_sequences_reject_pages() {
        let context = buffer().context;
        assert!(ReportCatalogBuffer::new(context.clone())
            .into_catalog()
            .is_none());

        let mut partial = ReportCatalogBuffer::new(context.clone());
        assert!(!partial
            .page(catalog_page(context.clone(), 0, 8, Some(8)))
            .unwrap());
        assert!(partial.into_catalog().is_none());

        let mut complete = ReportCatalogBuffer::new(context.clone());
        let reply = catalog_page(context.clone(), 0, 1, None);
        assert!(complete.page(reply.clone()).unwrap());
        let catalog = complete.into_catalog().unwrap();
        assert_eq!(catalog.context, context);
        assert_eq!(catalog.catalog_digest, "a".repeat(64));
        assert_eq!(catalog.reports.len(), 1);

        let mut repeated = ReportCatalogBuffer::new(context.clone());
        assert!(repeated.page(reply.clone()).unwrap());
        assert!(repeated.page(reply).is_err());
        assert!(repeated.into_catalog().is_none());

        let mut failed = ReportCatalogBuffer::new(context.clone());
        assert!(failed
            .page(catalog_page(context.clone(), 0, 9, None))
            .is_err());
        assert!(failed.page(catalog_page(context, 0, 1, None)).is_err());
        assert!(failed.into_catalog().is_none());
    }
    #[test]
    fn verified_report_rejects_mismatches_empty_duplicate_and_unsafe_content() {
        let json = "{\"ok\":true}";
        for kind in 0..7 {
            let mut b = buffer();
            let mut p = page(&b, json, 0, json, None);
            if let Reply::PlanReportPage {
                plan_id,
                context,
                digest,
                offset,
                data,
                next_offset,
            } = &mut p
            {
                match kind {
                    0 => *plan_id = "other".into(),
                    1 => context.revision += 1,
                    2 => *digest = "a".repeat(64),
                    3 => *offset = 1,
                    4 => data.clear(),
                    5 => *next_offset = Some(1),
                    _ => *digest = "invalid".into(),
                }
            }
            assert!(b.page(p).is_err());
        }
        for text in [
            "not JSON",
            "{\"a\":1,\"a\":2}",
            "{\"x\":\"\u{202e}\"}",
            "{\"x\":1}\n",
        ] {
            let mut b = buffer();
            assert!(b.page(page(&b, text, 0, text, None)).is_err());
        }
        let mut b = buffer();
        assert!(!b.page(page(&b, json, 0, &json[..1], Some(1))).unwrap());
        assert!(b.page(page(&b, json, 0, &json[..1], Some(1))).is_err());
        let mut b = buffer();
        let large = "x".repeat(REPORT_LIMIT + 1);
        assert!(b.page(page(&b, &large, 0, &large, None)).is_err());
    }
}

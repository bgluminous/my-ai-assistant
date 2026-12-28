use super::{PerformanceStream, SyncPhase, SyncProgress, TierStream};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SyncStream {
    Usage,
    ServiceTiers,
    TierSamples,
    Performance,
    ModelOutputSpeed,
}

impl From<TierStream> for SyncStream {
    fn from(stream: TierStream) -> Self {
        match stream {
            TierStream::Legacy => Self::ServiceTiers,
            TierStream::Sampling => Self::TierSamples,
        }
    }
}

impl From<PerformanceStream> for SyncStream {
    fn from(stream: PerformanceStream) -> Self {
        match stream {
            PerformanceStream::Performance => Self::Performance,
            PerformanceStream::ModelOutput => Self::ModelOutputSpeed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum StageProgress {
    Discovering {
        done: usize,
    },
    Files {
        done: usize,
        total: usize,
    },
    Feedback {
        done: usize,
        total: usize,
    },
    Saving,
    Upload {
        stream: SyncStream,
        done: usize,
        total: usize,
    },
    Download {
        stream: SyncStream,
        #[serde(flatten)]
        counts: DownloadProgress,
    },
}

impl StageProgress {
    pub(super) fn same_activity(self, other: Self) -> bool {
        match (self, other) {
            (Self::Upload { stream: a, .. }, Self::Upload { stream: b, .. })
            | (Self::Download { stream: a, .. }, Self::Download { stream: b, .. }) => a == b,
            _ => std::mem::discriminant(&self) == std::mem::discriminant(&other),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageMetrics {
    pub processed: u64,
    pub remaining: u64,
}

impl PageMetrics {
    pub(super) fn from_headers(headers: &reqwest::header::HeaderMap) -> Option<Self> {
        let count = |name: &str| {
            let value = headers.get(name)?.to_str().ok()?;
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            value.parse::<u64>().ok()
        };
        Some(Self {
            processed: count("x-sync-page-processed")?,
            remaining: count("x-sync-remaining")?,
        })
    }
}

/// One download pass, starting at the saved cursor. Only committed pages reach this counter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct DownloadProgress {
    pub received: usize,
    pub pages: usize,
    pub processed: u64,
    pub total: Option<u64>,
}

impl DownloadProgress {
    pub(super) fn saved(
        &mut self,
        received: usize,
        devices: usize,
        filtered: bool,
        more: bool,
        metrics: Option<PageMetrics>,
        page_limit: usize,
    ) {
        let returned = (received + devices) as u64;
        let next = metrics.and_then(|m| {
            if m.processed > page_limit as u64
                || m.processed < returned
                || (!filtered && m.processed != returned)
                || (more && m.processed == 0)
                || more != (m.remaining > 0)
            {
                return None;
            }
            let done = self.processed.checked_add(m.processed)?;
            let total = done.checked_add(m.remaining)?;
            // WebView numbers must remain exact. Missing or inconsistent hints only affect display.
            (total <= (1 << 53) - 1 && (self.pages == 0 || self.total == Some(total)))
                .then_some((done, total))
        });
        self.received += received;
        self.pages += 1;
        if let Some((done, total)) = next {
            self.processed = done;
            self.total = Some(total);
        } else {
            self.total = None;
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum ExchangeProgress {
    Connecting,
    Uploading {
        uploaded: usize,
        total: usize,
    },
    Downloading {
        records: usize,
        pages: usize,
        counts: DownloadProgress,
    },
    StreamUpload {
        stream: SyncStream,
        done: usize,
        total: usize,
    },
    StreamDownload {
        stream: SyncStream,
        counts: DownloadProgress,
    },
    Recovering,
}
impl SyncProgress {
    pub(super) fn stage(&mut self, phase: SyncPhase, detail: Option<StageProgress>) {
        let same_activity = match (self.detail, detail) {
            (Some(a), Some(b)) => a.same_activity(b),
            (None, None) => true,
            _ => false,
        };
        if self.phase != phase || !same_activity {
            self.stage_started_at = chrono::Utc::now().timestamp_millis();
        }
        self.phase = phase;
        self.detail = detail;
    }

    pub(super) fn exchange(&mut self, event: ExchangeProgress) {
        match event {
            ExchangeProgress::Connecting => {
                // A second handshake starts only after the reset transaction succeeded.
                if self.phase == SyncPhase::Recovering {
                    self.uploaded_records = 0;
                    self.upload_total = None;
                    self.downloaded_records = 0;
                    self.downloaded_pages = 0;
                }
                self.stage(SyncPhase::Connecting, None);
            }
            ExchangeProgress::Uploading { uploaded, total } => {
                self.stage(
                    SyncPhase::Uploading,
                    Some(StageProgress::Upload {
                        stream: SyncStream::Usage,
                        done: uploaded,
                        total,
                    }),
                );
                self.uploaded_records = uploaded;
                self.upload_total = Some(total);
            }
            ExchangeProgress::Downloading {
                records,
                pages,
                counts,
            } => {
                self.stage(
                    SyncPhase::Downloading,
                    Some(StageProgress::Download {
                        stream: SyncStream::Usage,
                        counts,
                    }),
                );
                self.downloaded_records = records;
                self.downloaded_pages = pages;
            }
            ExchangeProgress::StreamUpload {
                stream,
                done,
                total,
            } => {
                self.stage(
                    stream.phase(),
                    Some(StageProgress::Upload {
                        stream,
                        done,
                        total,
                    }),
                );
            }
            ExchangeProgress::StreamDownload { stream, counts } => {
                self.stage(
                    stream.phase(),
                    Some(StageProgress::Download { stream, counts }),
                );
            }
            ExchangeProgress::Recovering => self.stage(SyncPhase::Recovering, None),
        }
    }
}
impl SyncStream {
    fn phase(self) -> SyncPhase {
        match self {
            Self::ServiceTiers | Self::TierSamples => SyncPhase::ServiceTiers,
            Self::Performance | Self::ModelOutputSpeed => SyncPhase::ModelPerformance,
            Self::Usage => SyncPhase::Downloading,
        }
    }
}

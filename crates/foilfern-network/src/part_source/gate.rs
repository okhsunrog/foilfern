//! Bound uncached requests within a supplier batch. Source, model and
//! MPN requests have independent gates. Cached rows never wait on HTTP.
//! Retry-After accepts both seconds and HTTP dates (RFC 9110 §10.2.3).

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use reqwest::{Response, StatusCode, Url, header::RETRY_AFTER};
use tokio::sync::Mutex;
use tokio::time::{Instant, sleep, sleep_until};
use tokio_util::sync::CancellationToken;

use super::{Error, read_body, request};
use crate::NetworkAccessManager;

// Local pacing choices, not a claim about a supplier's quota.
const INTERVAL: Duration = Duration::from_millis(300);
const MAX_INLINE_WAIT: u64 = 2;

#[derive(Debug, Clone, Default)]
pub(super) struct Gate(Arc<Mutex<State>>);

#[derive(Debug, Default)]
struct State {
    last: Option<Instant>,
    paused: Option<Pause>,
    prior_denial: bool,
}

#[derive(Debug)]
struct Pause {
    since: Instant,
    seconds: u64,
    status: u16,
    limited: bool,
}

impl Pause {
    fn error(&self) -> Option<Error> {
        let seconds = self.seconds.saturating_sub(self.since.elapsed().as_secs());
        (seconds > 0).then_some(if self.limited {
            Error::RateLimited {
                status: self.status,
                retry_after_seconds: seconds,
            }
        } else {
            Error::Denied {
                retry_after_seconds: seconds,
            }
        })
    }
}

fn retry_seconds(response: &Response) -> Option<u64> {
    let s = response.headers().get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(seconds) = s.parse() {
        return Some(seconds);
    }
    let time = httpdate::parse_http_date(s).ok()?;
    let wait = time.duration_since(SystemTime::now()).unwrap_or_default();
    Some(wait.as_secs() + u64::from(wait.subsec_nanos() != 0))
}

impl Gate {
    pub(super) async fn fetch(
        &self,
        manager: &NetworkAccessManager,
        url: Url,
        referer: &str,
        limit: usize,
        cancel: CancellationToken,
    ) -> Result<Vec<u8>, Error> {
        let job = async {
            let mut state = self.0.lock().await;
            if let Some(error) = state.paused.as_ref().and_then(Pause::error) {
                return Err(error);
            }
            state.paused = None;
            let mut retried = false;
            let response = loop {
                if let Some(last) = state.last {
                    sleep_until(last + INTERVAL).await;
                }
                state.last = Some(Instant::now());
                let response = request(manager, url.clone(), referer).send().await?;
                let status = response.status();
                if !matches!(
                    status,
                    StatusCode::TOO_MANY_REQUESTS | StatusCode::FORBIDDEN
                ) {
                    state.prior_denial = false;
                    break response;
                }
                let hint = retry_seconds(&response);
                let limited = status == StatusCode::TOO_MANY_REQUESTS || hint.is_some();
                // A single denial can be specific to one article. Do
                // not replay it or penalize unrelated rows. Two in a row
                // pause the batch without claiming the server set a quota.
                let repeated = state.prior_denial;
                state.prior_denial = !limited;
                if !limited && !repeated {
                    break response;
                }
                let seconds = hint
                    .unwrap_or(if !limited {
                        30
                    } else if retried {
                        4
                    } else {
                        1
                    })
                    .max(1);
                drop(response);
                state.paused = Some(Pause {
                    since: Instant::now(),
                    seconds,
                    status: status.as_u16(),
                    limited,
                });
                if !limited || retried || seconds > MAX_INLINE_WAIT {
                    return Err(if limited {
                        Error::RateLimited {
                            status: status.as_u16(),
                            retry_after_seconds: seconds,
                        }
                    } else {
                        Error::Denied {
                            retry_after_seconds: seconds,
                        }
                    });
                }
                retried = true;
                sleep(Duration::from_secs(seconds)).await;
                state.paused = None;
            };
            // Only request starts and status decisions need serialization.
            drop(state);
            read_body(response, limit).await
        };
        tokio::select! {
            biased;
            _=cancel.cancelled()=>Err(Error::Cancelled),
            response=job=>response,
        }
    }
}

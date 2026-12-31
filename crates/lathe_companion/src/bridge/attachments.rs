use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use db::kvp::KeyValueStore;

pub(super) const MAX_ATTACHMENT_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_MESSAGE_ATTACHMENTS: usize = 4;
/// Uploads a phone may have waiting at once, sent or not.
const MAX_PENDING_ATTACHMENTS: usize = 8;
const MAX_PENDING_BYTES: usize = 16 * 1024 * 1024;
const MAX_ATTACHMENT_ID_BYTES: usize = 64;
const MAX_CHUNKS: u32 = 256;
/// How long after a phone's last chunk its unsent pictures are kept. Long
/// enough to upload a picture when it's picked and still be writing the
/// message that goes with it.
pub(super) const UPLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const IMAGE_SUPPORT_NAMESPACE: &str = "lathe_companion_image_support";
/// The formats agents take as image content.
const IMAGE_MIME_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

#[derive(Default)]
pub(super) struct Uploads {
    attachments: HashMap<String, Upload>,
    _expiry: Option<Task<()>>,
}

pub(super) struct Upload {
    mime_type: String,
    total: u32,
    received: u32,
    bytes: Vec<u8>,
}

impl Upload {
    fn is_complete(&self) -> bool {
        self.received == self.total
    }
}

/// Finished uploads taken for a message, with their ids so they can be put
/// back if the message isn't sent.
pub(super) type TakenUploads = Vec<(String, Upload)>;

pub(super) fn image_blocks(uploads: TakenUploads) -> Vec<acp::ContentBlock> {
    uploads
        .into_iter()
        .map(|(_, upload)| {
            acp::ContentBlock::Image(acp::ImageContent::new(
                STANDARD.encode(&upload.bytes),
                upload.mime_type,
            ))
        })
        .collect()
}

/// Which agents take pictures, by agent id, as their threads have shown.
pub(super) type ImageSupport = HashMap<String, bool>;

fn image_support_key(cx: &App) -> &'static str {
    ReleaseChannel::try_global(cx)
        .unwrap_or(ReleaseChannel::Dev)
        .dev_name()
}

pub(super) fn load_image_support(cx: &App) -> ImageSupport {
    KeyValueStore::global(cx)
        .scoped(IMAGE_SUPPORT_NAMESPACE)
        .read(image_support_key(cx))
        .log_err()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).log_err())
        .unwrap_or_default()
}

pub(super) fn accepts_images(thread: &AcpThread) -> bool {
    thread.prompt_capabilities().image.is_some()
}

impl Bridge {
    pub(super) fn receive_attachment_chunk(
        &mut self,
        device_id: &str,
        attachment_id: String,
        index: u32,
        total: u32,
        mime_type: &str,
        data: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), ErrorBody> {
        if attachment_id.is_empty()
            || attachment_id.len() > MAX_ATTACHMENT_ID_BYTES
            || total == 0
            || total > MAX_CHUNKS
            || index >= total
        {
            return Err(bad_chunk("That piece of a picture is malformed."));
        }
        let bytes = STANDARD
            .decode(data)
            .ok()
            .filter(|bytes| !bytes.is_empty())
            .ok_or_else(|| bad_chunk("That piece of a picture is malformed."))?;

        let uploads = self.uploads.entry(device_id.to_string()).or_default();
        let result = uploads.receive(attachment_id, index, total, mime_type, bytes);
        self.restart_upload_expiry(device_id, cx);
        result
    }

    fn restart_upload_expiry(&mut self, device_id: &str, cx: &mut Context<Self>) {
        let Some(uploads) = self.uploads.get_mut(device_id) else {
            return;
        };
        if uploads.attachments.is_empty() {
            self.uploads.remove(device_id);
            return;
        }
        uploads._expiry = Some(cx.spawn({
            let device_id = device_id.to_string();
            async move |this, cx| {
                cx.background_executor().timer(UPLOAD_TIMEOUT).await;
                this.update(cx, |this, _| {
                    this.uploads.remove(&device_id);
                })
                .log_err();
            }
        }));
    }

    /// Remembers whether the thread's agent takes pictures, so the phone can
    /// be told before that agent has a thread loaded, and across restarts.
    pub(super) fn learn_image_support(
        &mut self,
        thread: &Entity<AcpThread>,
        cx: &mut Context<Self>,
    ) {
        let (agent_id, accepts) = {
            let thread = thread.read(cx);
            (
                thread.connection().agent_id().0.to_string(),
                accepts_images(thread),
            )
        };
        if self.image_support.insert(agent_id, accepts) == Some(accepts) {
            return;
        }
        if let Some(json) = serde_json::to_string(&self.image_support).log_err() {
            let store = KeyValueStore::global(cx);
            let key = image_support_key(cx).to_string();
            cx.background_spawn(async move {
                store
                    .scoped(IMAGE_SUPPORT_NAMESPACE)
                    .write(key, json)
                    .await
                    .log_err();
            })
            .detach();
        }
        self.schedule_list_flush(cx);
    }

    /// Whether the phone's uploads with these ids are all finished and can
    /// go out in one message.
    pub(super) fn check_uploads(
        &self,
        device_id: &str,
        attachment_ids: &[String],
    ) -> Result<(), ErrorBody> {
        if attachment_ids.is_empty() {
            return Ok(());
        }
        if attachment_ids.len() > MAX_MESSAGE_ATTACHMENTS {
            return Err(ErrorBody::new(
                ErrorCode::BadMessage,
                format!("A message takes at most {MAX_MESSAGE_ATTACHMENTS} pictures."),
            ));
        }
        let distinct = attachment_ids.iter().collect::<HashSet<_>>();
        if distinct.len() != attachment_ids.len() {
            return Err(ErrorBody::new(
                ErrorCode::BadMessage,
                "A message can't carry the same picture twice.",
            ));
        }
        let all_complete = self.uploads.get(device_id).is_some_and(|uploads| {
            attachment_ids.iter().all(|attachment_id| {
                uploads
                    .attachments
                    .get(attachment_id)
                    .is_some_and(Upload::is_complete)
            })
        });
        if all_complete {
            Ok(())
        } else {
            Err(ErrorBody::new(
                ErrorCode::AttachmentNotFound,
                "Lathe no longer has that picture. Send it again.",
            ))
        }
    }

    /// Takes the phone's finished uploads, in the order given. Takes none of
    /// them unless all are there.
    pub(super) fn take_uploads(
        &mut self,
        device_id: &str,
        attachment_ids: &[String],
        cx: &mut Context<Self>,
    ) -> Result<TakenUploads, ErrorBody> {
        self.check_uploads(device_id, attachment_ids)?;
        let Some(uploads) = self.uploads.get_mut(device_id) else {
            return Ok(Vec::new());
        };
        let taken = attachment_ids
            .iter()
            .filter_map(|attachment_id| {
                let upload = uploads.attachments.remove(attachment_id)?;
                Some((attachment_id.clone(), upload))
            })
            .collect();
        self.restart_upload_expiry(device_id, cx);
        Ok(taken)
    }

    /// Puts back uploads whose message wasn't sent, so the phone can send
    /// them again without uploading them again.
    pub(super) fn restore_uploads(
        &mut self,
        device_id: &str,
        taken: TakenUploads,
        cx: &mut Context<Self>,
    ) {
        if taken.is_empty() {
            return;
        }
        self.uploads
            .entry(device_id.to_string())
            .or_default()
            .attachments
            .extend(taken);
        self.restart_upload_expiry(device_id, cx);
    }
}

impl Uploads {
    /// A chunk that can't be accepted drops its whole upload, so the phone
    /// starts that picture over instead of sending the rest.
    fn receive(
        &mut self,
        attachment_id: String,
        index: u32,
        total: u32,
        mime_type: &str,
        bytes: Vec<u8>,
    ) -> Result<(), ErrorBody> {
        if index == 0 {
            self.attachments.remove(&attachment_id);
            if !IMAGE_MIME_TYPES.contains(&mime_type) {
                return Err(bad_chunk("Lathe takes PNG, JPEG, GIF and WebP pictures."));
            }
            if self.attachments.len() >= MAX_PENDING_ATTACHMENTS {
                return Err(bad_chunk(
                    "Too many pictures are waiting. Send or remove some first.",
                ));
            }
        }
        let pending_bytes = self
            .attachments
            .values()
            .map(|upload| upload.bytes.len())
            .sum::<usize>();
        let upload = if index == 0 {
            self.attachments
                .entry(attachment_id.clone())
                .or_insert(Upload {
                    mime_type: mime_type.to_string(),
                    total,
                    received: 0,
                    bytes: Vec::new(),
                })
        } else {
            self.attachments.get_mut(&attachment_id).ok_or_else(|| {
                ErrorBody::new(
                    ErrorCode::AttachmentNotFound,
                    "Lathe no longer has that picture. Send it again.",
                )
            })?
        };

        // The phone sends a chunk again when its ack was lost with the
        // connection.
        if index > 0 && upload.total == total && upload.received == index + 1 {
            return Ok(());
        }
        let error = if upload.received != index || upload.total != total {
            Some(bad_chunk(
                "The pieces of that picture arrived out of order.",
            ))
        } else if upload.bytes.len() + bytes.len() > MAX_ATTACHMENT_BYTES {
            Some(bad_chunk(format!(
                "A picture can be at most {} MB.",
                MAX_ATTACHMENT_BYTES / (1024 * 1024)
            )))
        } else if pending_bytes + bytes.len() > MAX_PENDING_BYTES {
            Some(bad_chunk(
                "Too many pictures are waiting. Send or remove some first.",
            ))
        } else {
            None
        };
        if let Some(error) = error {
            self.attachments.remove(&attachment_id);
            return Err(error);
        }
        upload.bytes.extend_from_slice(&bytes);
        upload.received += 1;
        Ok(())
    }
}

fn bad_chunk(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::BadMessage, message)
}

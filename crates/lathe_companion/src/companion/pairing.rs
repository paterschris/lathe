//! Pairing a phone: the QR handshake, approving or refusing it, and revoking devices.

use super::*;

impl Companion {
    pub fn start_pairing(&mut self, cx: &mut Context<Self>) -> Result<()> {
        if self.status != ConnectionStatus::Connected {
            return Err(anyhow!("Lathe isn't connected to the companion relay"));
        }
        let identity = self.identity.as_ref().context("no desktop identity")?;
        let mut token = vec![0u8; 16];
        crypto::fill_random(&mut token);
        let relay_url = CompanionSettings::get_global(cx).relay_url.clone();
        let qr_payload = pairing_payload(
            &relay_url,
            identity,
            &crypto::encode_url_safe(&token),
            &desktop_name(self.channel),
        );
        self.send(json!({ "type": "pairing_open", "ttl_seconds": PAIRING_WINDOW.as_secs() }));
        self.pairing_token = Some(token);
        let web_link = pairing_web_link(&relay_url, &qr_payload);
        self.pairing = Some(PairingState::WaitingForScan {
            qr_payload,
            web_link,
            expires_at: SystemTime::now() + PAIRING_WINDOW,
        });
        telemetry::event!("Companion Pairing Started");
        cx.emit(CompanionEvent::Changed);
        cx.notify();
        Ok(())
    }

    pub fn cancel_pairing(&mut self, cx: &mut Context<Self>) {
        if self.pairing.take().is_some() {
            self.pairing_token = None;
            self.send(json!({ "type": "pairing_close" }));
            cx.emit(CompanionEvent::Changed);
            cx.notify();
        }
    }

    pub(super) fn handle_pairing_request(
        &mut self,
        message: &Value,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let Some(PairingState::WaitingForScan { expires_at, .. }) = &self.pairing else {
            return Err(anyhow!("not pairing"));
        };
        if SystemTime::now() > *expires_at {
            return Err(anyhow!("the pairing window has expired"));
        }
        let identity = self.identity.as_ref().context("no desktop identity")?;
        let relay_device_id = message["device_id"]
            .as_str()
            .context("sealed request has no device id")?;
        let ciphertext = message["ciphertext"]
            .as_str()
            .context("missing ciphertext")?;
        let request: SealedPairRequest = serde_json::from_slice(&identity.unseal(ciphertext)?)
            .context("malformed pairing request")?;
        if request.kind != "pair_request" {
            return Err(anyhow!("unexpected sealed message {}", request.kind));
        }
        let token = self.pairing_token.as_deref().context("no pairing token")?;
        let presented = crypto::decode_either(&request.token).context("malformed pairing token")?;
        if !crypto::constant_time_eq(&presented, token) {
            return Err(anyhow!("wrong pairing token"));
        }
        // The relay routes the answer by the id the pairing socket connected
        // with, so the sealed request has to agree with it.
        if request.device_id != relay_device_id {
            return Err(anyhow!("device id doesn't match the pairing connection"));
        }
        crypto::decode_key(&request.device_sign_pk)?;
        crypto::decode_key(&request.device_box_pk)?;

        let device_name: String = request.device_name.chars().take(100).collect();
        self.pairing = Some(PairingState::AwaitingApproval(PairingRequest {
            device_id: request.device_id,
            device_name: if device_name.trim().is_empty() {
                "Phone".into()
            } else {
                device_name
            },
            sign_public_key: request.device_sign_pk,
            box_public_key: request.device_box_pk,
        }));
        cx.emit(CompanionEvent::Changed);
        cx.notify();
        Ok(())
    }

    /// Accepts or rejects the phone waiting for approval.
    pub fn respond_to_pairing(&mut self, accept: bool, cx: &mut Context<Self>) -> Result<()> {
        let Some(PairingState::AwaitingApproval(request)) = self.pairing.clone() else {
            return Err(anyhow!("no phone is waiting for approval"));
        };
        let identity = self.identity.clone().context("no desktop identity")?;
        let box_key = PublicKey::from_bytes(crypto::decode_key(&request.box_public_key)?);

        let reply = if accept {
            let device = PairedDevice {
                device_id: request.device_id.clone(),
                name: request.device_name.clone(),
                sign_public_key: request.sign_public_key.clone(),
                box_public_key: request.box_public_key.clone(),
                paired_at: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|duration| duration.as_secs())
                    .unwrap_or_default(),
                muted_workspaces: Vec::new(),
            };
            self.send(authorize_message(&device));
            self.devices
                .retain(|existing| existing.device_id != device.device_id);
            self.devices.push(device);
            save_devices(self.channel, &self.devices, cx);
            json!({
                "type": "pair_accepted",
                "desktop_name": desktop_name(self.channel),
                "channel": self.channel.dev_name(),
            })
        } else {
            json!({ "type": "pair_rejected" })
        };

        let (nonce, ciphertext) = identity.encrypt_for(&box_key, reply.to_string().as_bytes())?;
        let seq = self.next_seq();
        self.send(json!({
            "type": "frame",
            "device_id": request.device_id,
            "seq": seq,
            "nonce": nonce,
            "ciphertext": ciphertext,
        }));
        self.send(json!({ "type": "pairing_close" }));
        self.pairing_token = None;
        self.pairing = accept.then(|| PairingState::Paired {
            device_name: request.device_name,
        });
        telemetry::event!("Companion Pairing Completed", accepted = accept);
        cx.emit(CompanionEvent::Changed);
        cx.notify();
        Ok(())
    }

    pub fn revoke(&mut self, device_id: &str, cx: &mut Context<Self>) {
        self.devices.retain(|device| device.device_id != device_id);
        self.online.remove(device_id);
        cx.emit(CompanionEvent::DeviceRemoved(device_id.to_string()));
        self.send(json!({ "type": "revoke_device", "device_id": device_id }));
        save_devices(self.channel, &self.devices, cx);
        cx.emit(CompanionEvent::Changed);
        cx.notify();
    }
}

pub(super) fn authorize_message(device: &PairedDevice) -> Value {
    json!({
        "type": "authorize_device",
        "device_id": device.device_id,
        "sign_pk": device.sign_public_key,
        "name": device.name,
    })
}

fn pairing_payload(relay_url: &str, identity: &Identity, token: &str, name: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("v", "1")
        .append_pair("relay", relay_url)
        .append_pair("desktop_id", &identity.desktop_id())
        .append_pair(
            "desktop_pk",
            &crypto::encode_url_safe(identity.box_public_key().as_bytes()),
        )
        .append_pair("token", token)
        .append_pair("name", name)
        .finish();
    format!("lathe-companion://pair?{query}")
}

/// The relay's `/pair` page with the pairing in the fragment, which browsers
/// never send to a server, so the token stays out of the relay's logs.
pub(super) fn pairing_web_link(relay_url: &str, qr_payload: &str) -> Option<String> {
    let query = qr_payload.split_once('?')?.1;
    let mut url = url::Url::parse(relay_url).ok()?;
    let scheme = match url.scheme() {
        "wss" => "https",
        "ws" => "http",
        _ => return None,
    };
    url.set_scheme(scheme).ok()?;
    url.set_path("/pair");
    url.set_query(None);
    url.set_fragment(Some(query));
    Some(url.to_string())
}

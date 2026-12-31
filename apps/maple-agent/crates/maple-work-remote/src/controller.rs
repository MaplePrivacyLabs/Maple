//! Controller-only half of the existing Work v7 protocol.
//!
//! Store callbacks run at the protocol boundaries. They must check the current
//! account and generation, and persist atomically before returning. Only an
//! explicit user action ever supplies a code. Recovery confirms an existing
//! grant by its window and cannot repeat the attempt.
use crate::{pairing, wire};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, SecretKey,
    endpoint::{Connection, RecvStream},
};
use maple_sdk::remote::{
    RegisterRemoteDevice, RemoteAddresses, RemoteRegistration, RemoteWindowInit,
};
use std::time::Duration;
use uuid::Uuid;

#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub account: &'a str,
    pub project: &'a str,
    pub deployment: &'a str,
    pub channel: &'a str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Checkpoint {
    /// Before sending the first code-derived byte.
    Reserve,
    /// After verifying the host proof, before the final confirmation.
    Verified,
    /// Only after an acknowledgement for this exact pairing window.
    Confirmed,
}

impl Scope<'_> {
    pub fn hello(&self, mode: wire::Mode) -> wire::Hello {
        wire::Hello {
            version: wire::VERSION,
            minimum_version: wire::VERSION,
            account: self.account.into(),
            project: self.project.into(),
            deployment: self.deployment.into(),
            channel: self.channel.into(),
            mode,
        }
    }
    pub fn context<'a>(
        &'a self,
        controller: &'a EndpointId,
        execution: &'a EndpointId,
        window: &'a [u8; 16],
    ) -> pairing::Context<'a> {
        pairing::Context {
            controller: controller.as_bytes(),
            execution: execution.as_bytes(),
            account: self.account,
            project: self.project,
            deployment: self.deployment,
            channel: self.channel,
            window,
        }
    }
    pub fn registration(
        &self,
        key: &SecretKey,
        addresses: RemoteAddresses,
        name: String,
        enabled: bool,
        window: Option<RemoteWindowInit>,
    ) -> Result<RegisterRemoteDevice, String> {
        let registration = RemoteRegistration {
            account: self.account.parse().map_err(|_| "Invalid account")?,
            project: self.project.parse().map_err(|_| "Invalid project")?,
            deployment: self.deployment.into(),
            channel: self.channel.into(),
            endpoint: key.public().to_string(),
            name,
            addresses,
            accepting_connections: enabled,
            window,
        };
        let signature = key
            .sign(
                &registration
                    .proof_message()
                    .map_err(|_| "Invalid registration")?,
            )
            .to_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Ok(RegisterRemoteDevice {
            registration,
            signature,
        })
    }
    pub async fn pair<F, Fut>(
        &self,
        endpoint: &Endpoint,
        address: EndpointAddr,
        window: Uuid,
        admission: String,
        code: pairing::Code,
        mut checkpoint: F,
    ) -> Result<(), String>
    where
        F: FnMut(Checkpoint) -> Fut,
        Fut: Future<Output = Result<(), String>>,
    {
        let peer = address.id;
        let controller = endpoint.id();
        let proof =
            pairing::Controller::new(code, &self.context(&controller, &peer, window.as_bytes()))?;
        let exchange = async {
            let connection = endpoint
                .connect(address, wire::ALPN)
                .await
                .map_err(|_| "Could not connect to the other computer")?;
            if connection.remote_id() != peer {
                return Err("The remote identity changed".into());
            }
            let (mut tx, mut rx) = connection
                .open_bi()
                .await
                .map_err(|_| "Pairing connection closed")?;
            wire::write(
                &mut tx,
                &self.hello(wire::Mode::Pair {
                    window: *window.as_bytes(),
                    admission,
                }),
                wire::MAX_PREFACE,
            )
            .await
            .map_err(|e| e.to_string())?;
            // Reserve immediately before the first code-derived byte. A failed
            // dial does not burn a window, but a partial proof can never retry.
            checkpoint(Checkpoint::Reserve).await?;
            wire::write(&mut tx, &proof.message(), wire::MAX_PREFACE)
                .await
                .map_err(|e| e.to_string())?;
            let answer: Result<(Vec<u8>, Vec<u8>), wire::Refusal> =
                wire::read(&mut rx, wire::MAX_PREFACE)
                    .await
                    .map_err(|e| e.to_string())?;
            let (message, host_tag) = answer.map_err(|e| e.message)?;
            let tag = proof.confirm(message, &host_tag)?;
            checkpoint(Checkpoint::Verified).await?;
            wire::write(&mut tx, &tag.as_slice(), wire::MAX_PREFACE)
                .await
                .map_err(|e| e.to_string())?;
            let grant: Result<[u8; 16], wire::Refusal> = wire::read(&mut rx, wire::MAX_PREFACE)
                .await
                .map_err(|e| e.to_string())?;
            let grant = grant.map_err(|e| e.message)?;
            if grant != *window.as_bytes() {
                return Err("Invalid pairing acknowledgement".into());
            }
            checkpoint(Checkpoint::Confirmed).await?;
            tx.finish().map_err(|_| "Pairing connection closed")?;
            Ok::<_, String>(())
        };
        tokio::time::timeout(Duration::from_secs(20), exchange)
            .await
            .map_err(|_| "Pairing timed out; open a new window before retrying")?
    }
    /// A lost acknowledgement only authorizes a query for the same window.
    pub async fn confirm(
        &self,
        endpoint: &Endpoint,
        address: EndpointAddr,
        window: [u8; 16],
    ) -> Result<(), String> {
        let peer = address.id;
        let confirm = async {
            let connection = endpoint
                .connect(address, wire::ALPN)
                .await
                .map_err(|_| "Could not reconnect to confirm pairing")?;
            if connection.remote_id() != peer {
                return Err("Remote identity changed".to_string());
            }
            let (mut tx, mut rx) = connection
                .open_bi()
                .await
                .map_err(|_| "Remote connection closed")?;
            wire::write(
                &mut tx,
                &self.hello(wire::Mode::ConfirmGrant { window }),
                wire::MAX_PREFACE,
            )
            .await
            .map_err(|e| e.to_string())?;
            let confirmed: Result<[u8; 16], wire::Refusal> = wire::read(&mut rx, wire::MAX_PREFACE)
                .await
                .map_err(|e| e.to_string())?;
            if confirmed.map_err(|e| e.message)? != window {
                return Err("Invalid grant acknowledgement".into());
            }
            Ok(())
        };
        tokio::time::timeout(Duration::from_secs(15), confirm)
            .await
            .map_err(|_| "Pairing acknowledgement is still pending; reconnect to confirm it")?
    }

    pub async fn connect(
        &self,
        endpoint: &Endpoint,
        address: EndpointAddr,
    ) -> Result<(Connection, RecvStream), String> {
        let peer = address.id;
        let connection = tokio::time::timeout(
            Duration::from_secs(10),
            endpoint.connect(address, wire::ALPN),
        )
        .await
        .map_err(|_| "Remote computer is not reachable")?
        .map_err(|_| "Remote computer is not reachable")?;
        if connection.remote_id() != peer {
            return Err("Remote identity changed".into());
        }
        let (mut tx, mut rx) = connection
            .open_bi()
            .await
            .map_err(|_| "Remote connection closed")?;
        wire::write(&mut tx, &self.hello(wire::Mode::Control), wire::MAX_PREFACE)
            .await
            .map_err(|e| e.to_string())?;
        read_control_ack(&mut rx).await?;
        tx.finish().map_err(|_| "Remote handshake closed")?;
        Ok((connection, rx))
    }
}

pub async fn read_control_ack(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
) -> Result<(), String> {
    let accepted: Result<(), wire::Refusal> = tokio::time::timeout(
        Duration::from_secs(10),
        wire::read(reader, wire::MAX_PREFACE),
    )
    .await
    .map_err(|_| "Remote handshake timed out")?
    .map_err(|error| match error {
        wire::Error::InvalidFrame | wire::Error::Incompatible => {
            format!("Remote access ended: {error}")
        }
        _ => error.to_string(),
    })?;
    accepted.map_err(wire::Refusal::into_error)
}

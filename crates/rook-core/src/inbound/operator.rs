//! Local operator controls survive revocation. Never expose these through
//! the phone's authenticated task adapter or accept a caller-selected run ID.
use super::*;
use rook_proto::work::{Action, IdentifiedControl, RunIdentity, Status};

pub(super) fn registration(device: &str) -> Result<[u8; 16]> {
    let mut bytes = [0; 16];
    hex::decode_to_slice(device, &mut bytes)
        .map_err(|_| bad("expected a full controller registration id"))?;
    Ok(bytes)
}
pub(super) fn owns(r: &Receipt, device: [u8; 16]) -> bool {
    matches!(r.ingress,Some(Ingress::Controller{registration,..}) if registration==device)
}
fn header(rook: &Rook, identity: &RunIdentity) -> Result<managed::Saved> {
    let saved: managed::Saved = serde_json::from_slice(&managed::header_bytes(rook, &identity.id)?)?;
    if saved.run.identity() != *identity {
        return Err(bad("controller task generation changed"));
    }
    Ok(saved)
}

pub(super) fn summary(rook: &Rook, r: &Receipt) -> Value {
    let mut row = json!({"id":r.id,"route":r.route,"received_at":r.received_at,"status":r.state,
        "can_cancel":r.state=="pending" && r.run.is_none()});
    if let Some(run) = &r.run {
        match header(rook, run) {
            Ok(saved) => {
                row["status"] = json!(saved.run.status);
                row["active"] = json!(saved.active.is_some());
                row["can_cancel"] = json!(!saved.run.status.terminal());
                row["generation"] = json!(run.generation);
                row["run"] = json!(run.id);
            }
            Err(_) => row["status"] = json!("unavailable"),
        }
    }
    row
}
pub(super) fn cancel(rook: &Rook, r: &Receipt, run: &RunIdentity) -> Result<Value> {
    let saved = header(rook, run)?;
    if saved.run.status != Status::Cancelled {
        if saved.run.status.terminal() {
            return Err(bad("task already finished"));
        }
        let key =
            ObjectId::of(format!("operator-controller-cancel\0{}\0{}", r.id, run.generation).as_bytes())
                .to_hex();
        managed::control_identified(
            rook,
            &run.id,
            IdentifiedControl { id: key, generation: run.generation.clone(), action: Action::Cancel },
        )?;
    }
    Ok(summary(rook, r))
}

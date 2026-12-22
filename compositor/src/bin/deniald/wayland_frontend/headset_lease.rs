//! VR headsets on a display connector (`wp_drm_lease_device_v1`).
//!
//! The kernel marks a headset's connector `non-desktop`; Denial never lights
//! one (`output_topology`). A VR runtime (Monado, SteamVR, or an X11 one
//! through Xwayland) leases the connector with a CRTC and its planes, and
//! presents to it with its own timing.
//!
//! What a headset needs is set aside when it is plugged in, so a lease cannot
//! fail later over a plane an output took. A lease ends with its client, with
//! the headset, and whenever Denial gives up or resets the device: the next
//! scan then offers the headset again.

use smithay::backend::drm::{DrmDevice, DrmDeviceFd, DrmNode, PlaneClaim};
use smithay::reexports::drm::control::{connector, crtc, plane};
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::wayland::drm_lease::{
    DrmLease, DrmLeaseBuilder, DrmLeaseHandler, DrmLeaseRequest, DrmLeaseState, LeaseRejected,
};
use tracing::{info, warn};

use super::{OutputId, RuntimeState, WaylandFrontend, output_metadata, security_context};
use crate::output_topology::ConnectedConnector;

pub(super) struct HeadsetLeases {
    /// None where the device's node cannot be opened for clients.
    protocol: Option<DrmLeaseState>,
    /// The headsets of the last scan [`Self::synchronize`] saw.
    seen: Vec<(connector::Handle, crtc::Handle)>,
    offers: Vec<Offer>,
    /// One per offer: a request comes in where the DRM device is out of
    /// reach, and a builder starts from the device.
    builders: Vec<DrmLeaseBuilder>,
    active: Vec<DrmLease>,
}

/// A headset and what it takes to drive it, kept from Denial's own outputs.
struct Offer {
    connector: connector::Handle,
    crtc: crtc::Handle,
    planes: Vec<(plane::Handle, PlaneClaim)>,
}

impl HeadsetLeases {
    pub(super) fn new(display: &DisplayHandle, device: &DrmDeviceFd) -> Self {
        let protocol = DrmNode::from_file(device)
            .map_err(|error| error.to_string())
            .and_then(|node| {
                DrmLeaseState::new_with_filter::<RuntimeState, _>(
                    display,
                    &node,
                    security_context::is_unsandboxed_client,
                )
                .map_err(|error| error.to_string())
            })
            .inspect_err(|error| warn!(%error, "VR headsets cannot be leased"))
            .ok();
        Self {
            protocol,
            seen: Vec::new(),
            offers: Vec::new(),
            builders: Vec::new(),
            active: Vec::new(),
        }
    }

    /// Offers the headsets of the last connector scan, and withdraws the ones
    /// that are gone with their leases.
    pub(super) fn synchronize(&mut self, drm: &DrmDevice, headsets: &[ConnectedConnector]) {
        let Some(protocol) = self.protocol.as_mut() else {
            return;
        };
        let current = headsets
            .iter()
            .map(|headset| (headset.info.handle(), headset.crtc));
        if !current.clone().eq(self.seen.iter().copied()) {
            self.seen = current.collect();
            let seen = &self.seen;
            let active = &mut self.active;
            self.offers.retain(|offer| {
                let stays = seen.contains(&(offer.connector, offer.crtc));
                if !stays {
                    withdraw(protocol, active, offer.connector);
                }
                stays
            });
            for headset in headsets {
                let connector = headset.info.handle();
                if self.offers.iter().any(|offer| offer.connector == connector) {
                    continue;
                }
                let name = headset.info.to_string();
                let Some(planes) = claim_planes(drm, headset.crtc) else {
                    warn!(headset = name, crtc = ?headset.crtc, "no free plane for a VR headset");
                    continue;
                };
                let id = OutputId(u64::from(u32::from(connector)));
                let description = output_metadata::read(drm.device_fd(), id, &name).map_or_else(
                    || name.clone(),
                    |display| format!("{} {}", display.make, display.model),
                );
                info!(headset = name, description, "VR headset can be leased");
                protocol.add_connector::<RuntimeState>(connector, name, description);
                self.offers.push(Offer {
                    connector,
                    crtc: headset.crtc,
                    planes,
                });
            }
        }
        while self.builders.len() < self.offers.len() {
            self.builders.push(DrmLeaseBuilder::new(drm));
        }
    }

    /// Ends every lease and withdraws every headset: Denial loses or resets
    /// the device they are leased from.
    pub(super) fn end(&mut self) {
        self.seen.clear();
        let offers = std::mem::take(&mut self.offers);
        if let Some(protocol) = self.protocol.as_mut() {
            for offer in offers {
                withdraw(protocol, &mut self.active, offer.connector);
            }
        }
    }
}

impl WaylandFrontend {
    pub(crate) fn synchronize_headset_leases(
        &mut self,
        drm: &DrmDevice,
        headsets: &[ConnectedConnector],
    ) {
        self.headset_leases.synchronize(drm, headsets);
    }

    pub(crate) fn end_headset_leases(&mut self) {
        self.headset_leases.end();
    }
}

/// The withdrawal goes first: Smithay offers the connector of a lease that
/// ends again.
fn withdraw(
    protocol: &mut DrmLeaseState,
    active: &mut Vec<DrmLease>,
    connector: connector::Handle,
) {
    protocol.withdraw_connector(connector);
    active.retain(|lease| !lease.connectors().any(|leased| *leased == connector));
}

/// A primary plane for `crtc`, and a cursor plane where one is free.
fn claim_planes(drm: &DrmDevice, crtc: crtc::Handle) -> Option<Vec<(plane::Handle, PlaneClaim)>> {
    let planes = drm.planes(&crtc).ok()?;
    let free = |candidates: &[smithay::backend::drm::PlaneInfo]| {
        candidates
            .iter()
            .find_map(|plane| Some((plane.handle, drm.claim_plane(plane.handle, crtc)?)))
    };
    let primary = free(&planes.primary)?;
    Some(
        std::iter::once(primary)
            .chain(free(&planes.cursor))
            .collect(),
    )
}

impl DrmLeaseHandler for RuntimeState {
    fn drm_lease_state(&mut self, _node: DrmNode) -> &mut DrmLeaseState {
        self.frontend_mut()
            .headset_leases
            .protocol
            .as_mut()
            .expect("lease objects come from the lease global")
    }

    fn lease_request(
        &mut self,
        _node: DrmNode,
        request: DrmLeaseRequest,
    ) -> Result<DrmLeaseBuilder, LeaseRejected> {
        let HeadsetLeases {
            offers, builders, ..
        } = &mut self.frontend_mut().headset_leases;
        let wanted = request
            .connectors
            .iter()
            .map(|connector| offers.iter().find(|offer| offer.connector == *connector))
            .collect::<Option<Vec<_>>>()
            .filter(|wanted| !wanted.is_empty())
            .ok_or_else(LeaseRejected::default)?;
        let mut builder = builders.pop().ok_or_else(LeaseRejected::default)?;
        for offer in wanted {
            builder.add_connector(offer.connector);
            builder.add_crtc(offer.crtc);
            for (plane, claim) in &offer.planes {
                builder.add_plane(*plane, claim.clone());
            }
        }
        Ok(builder)
    }

    fn new_active_lease(&mut self, _node: DrmNode, lease: DrmLease) {
        info!(lease = lease.id(), "VR headset leased");
        self.frontend_mut().headset_leases.active.push(lease);
    }

    fn lease_destroyed(&mut self, _node: DrmNode, lease_id: u32) {
        info!(lease = lease_id, "VR headset lease ended");
        self.frontend_mut()
            .headset_leases
            .active
            .retain(|lease| lease.id() != lease_id);
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
//! What this conversation may use: the switches of the launcher, the reach of its tools
//! and the tool servers.
use super::{settings::Settings, *};
use psys_kit::external::{External, Server};

pub(super) struct Access {
    pub switches: crate::pieria::Switches,
    pub off: crate::pieria::Off,
    /// The agent can change what it says about itself.
    pub own_side: bool,
    pub reach: Reach,
    pub contexts: Arc<crate::contexts::Contexts>,
    servers: Vec<Server>,
    folder: String,
    /// The tool servers, each a child process or a connection once it is used.
    pub external: External,
    pub scenarios: bool,
}

impl Access {
    /// The tool servers in `folder`. A saved session's programs start in the one it recorded.
    pub fn servers_in(&self, folder: &str) -> Result<External, Failure> {
        match folder == self.folder {
            true => Ok(self.external.clone()),
            false => External::new(self.servers.clone(), folder).map_err(unset),
        }
    }
}

pub(super) fn decide(ask: Ask, settings: &Settings, folder: &Folder) -> Result<Access, Failure> {
    let Ask {
        product, bridged, ..
    } = ask;
    let pieria = settings.pieria;
    let switches = product.switches(settings.opens_spaces)?;
    if !pieria && !switches.named().is_empty() {
        eprintln!(
            "psyche: {} has no effect without the lachesis engine. Add lachesis to --engines or PSYCHE_ENGINES",
            switches.named().join(", ")
        );
    }
    let own_side = pieria && {
        let parts = product.parts(false)?;
        parts.self_preference_and_growth || parts.mood_and_closeness
    };
    let reach = match product.approvals {
        // A bridge host grants its own fixed tools and never the whole account.
        _ if folder.unconfined && !bridged => Reach::Full,
        Approvals::Workspace => Reach::Workspace,
        Approvals::Every => Reach::Confined,
    };
    let contexts = crate::contexts::Contexts::new(&product.packs, &product.agent)?;
    // A client that fixes its own tools gets none of the others.
    let servers = match bridged {
        true => Vec::new(),
        false => crate::external::servers(&product.mcp_servers)?,
    };
    Ok(Access {
        off: switches.off(pieria),
        switches,
        own_side,
        reach,
        contexts: Arc::new(contexts),
        external: External::new(servers.clone(), &folder.path).map_err(unset)?,
        servers,
        folder: folder.path.clone(),
        scenarios: !bridged && std::env::var_os(crate::scenarios::INSIDE).is_none(),
    })
}

//! Which port carries which link (design 23).
//!
//! Every link has its own port, so that an iptables rule on one port cuts
//! exactly one link, in both directions. With `n` nodes there are `n * n`
//! ports: node `x` accepts connections from peer `y` on `link(x, y)`, and
//! from clients on `client(x)`, which is the diagonal `link(x, x)`.

use evocation_core::NodeId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ports {
    nodes: u32,
    list: Vec<u16>,
}

impl Ports {
    /// The layout for a list of `n * n` ports, row by row.
    pub fn new(list: Vec<u16>) -> Result<Ports, String> {
        let nodes = (1..=64u32)
            .find(|n| (n * n) as usize == list.len())
            .ok_or_else(|| format!("{} ports is not n * n for a cluster of n nodes", list.len()))?;
        Ok(Ports { nodes, list })
    }

    pub fn nodes(&self) -> u32 {
        self.nodes
    }

    /// The port on which node `to` accepts messages from peer `from`.
    pub fn link(&self, to: NodeId, from: NodeId) -> u16 {
        self.list[(to.0 * self.nodes + from.0) as usize]
    }

    /// The port on which node `node` accepts clients.
    pub fn client(&self, node: NodeId) -> u16 {
        self.link(node, node)
    }

    /// Every port that carries traffic into `node`: its client port and one
    /// link per peer.
    pub fn inbound(&self, node: NodeId) -> Vec<u16> {
        (0..self.nodes)
            .map(|from| self.link(node, NodeId(from)))
            .collect()
    }

    pub fn list(&self) -> &[u16] {
        &self.list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_link_and_client_has_its_own_port() {
        let ports = Ports::new((100..109).collect()).unwrap();
        assert_eq!(ports.nodes(), 3);
        assert_eq!(ports.link(NodeId(1), NodeId(2)), 105);
        assert_eq!(ports.link(NodeId(2), NodeId(1)), 107);
        assert_eq!(ports.client(NodeId(2)), 108);
        assert_eq!(ports.inbound(NodeId(0)), vec![100, 101, 102]);
        assert!(Ports::new(vec![1, 2, 3]).is_err());
    }
}

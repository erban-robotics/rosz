//! 图里有 server 的服务与 action 各是什么类型 (取自 server 的 token), 供不知道类型的调用方 (如命令行) 查.

use std::collections::{BTreeMap, BTreeSet};

use hiroz::entity::{EndpointKind, Entity};

use crate::session::Session;
use crate::transport::ros_type;

const SEND_GOAL_ENDPOINT: &str = "/_action/send_goal";

impl Session {
    /// 各服务名 (带首 `/`) 与其类型 `包/srv/类型`. 正常只有一种, 同名的几个 server 类型不同时全部列出. 含 action 的内部服务.
    pub fn services(&self) -> BTreeMap<String, BTreeSet<String>> {
        let graph = self.transport().node().graph();
        let mut services = BTreeMap::<String, BTreeSet<String>>::new();
        for (name, _) in graph.get_service_names_and_types() {
            for server in graph.get_entities_by_service(EndpointKind::Service, &name) {
                if let Entity::Endpoint(server) = &*server
                    && let Some(type_info) = &server.type_info
                {
                    services.entry(name.clone()).or_default().insert(ros_type(&type_info.name));
                }
            }
        }
        services
    }

    /// 各 action 名 (带首 `/`) 与其类型 `包/action/类型`, 由 send_goal 服务得出. 其余同 [`Session::services`].
    pub fn actions(&self) -> BTreeMap<String, BTreeSet<String>> {
        let action = |(name, types): (String, BTreeSet<String>)| {
            let types = types.iter().filter_map(|name| name.strip_suffix("_SendGoal")).map(str::to_owned);
            Some((name.strip_suffix(SEND_GOAL_ENDPOINT)?.to_owned(), types.collect()))
        };
        self.services().into_iter().filter_map(action).collect()
    }
}

use crate::control::{control_router, ControlState};
use crate::twin::Twin;
use crate::world::World;
use axum::extract::Request;
use axum::Router;
use std::collections::HashMap;
use std::sync::Arc;
use tower::ServiceExt;

pub fn build_app(
    world: Arc<World>,
    twins: Vec<Arc<dyn Twin>>,
    admin_token: Option<String>,
) -> Router {
    build_app_with_console(world, twins, admin_token, None)
}

pub fn build_app_with_console(
    world: Arc<World>,
    twins: Vec<Arc<dyn Twin>>,
    admin_token: Option<String>,
    console: Option<Router>,
) -> Router {
    let mut twin_map = HashMap::new();
    let mut twin_order = Vec::new();
    let mut host_routers: HashMap<String, Router> = HashMap::new();
    let mut mounted = Router::new();

    for twin in twins {
        let name = twin.name().to_string();
        let router = twin.router(world.clone());
        let mount = twin.mount();
        if mount == "/" {
            mounted = mounted.merge(router.clone());
        } else {
            mounted = mounted.nest(mount, router.clone());
        }
        for host in twin.hosts() {
            host_routers.insert(host.to_ascii_lowercase(), router.clone());
        }
        twin_order.push(name.clone());
        twin_map.insert(name, twin);
    }

    let ctrl_state = ControlState {
        world,
        twins: Arc::new(twin_map),
        twin_order: Arc::new(twin_order),
        admin_token,
    };

    let mut base = Router::new()
        .nest("/_twin", control_router(ctrl_state))
        .merge(mounted);
    if let Some(console) = console {
        base = base.merge(console);
    }

    let host_routers = Arc::new(host_routers);
    let fallback_app = base.clone();

    Router::new().fallback(move |req: Request| {
        let host_routers = host_routers.clone();
        let fallback_app = fallback_app.clone();
        async move {
            let host = req
                .headers()
                .get(http::header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(|h| h.split(':').next().unwrap_or(h).to_ascii_lowercase());
            if let Some(h) = host
                && let Some(router) = host_routers.get(&h)
            {
                return router.clone().oneshot(req).await.unwrap();
            }
            fallback_app.oneshot(req).await.unwrap()
        }
    })
}

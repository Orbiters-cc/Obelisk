//! `vr try`: Obelisk's own small world on the headset, by the way every game
//! goes, without Steam, an account or a game.
use super::packs;
use crate::{
    events::{Event, Sink},
    failure::{Failure, LAUNCH_FAILED},
    places::Places,
};
use game_runtime::{sessions::State, gog::Gog, supervisor::Phase, vr::world};

/// It is no app of Steam's.
const APP: u32 = 0;

pub async fn show(places: &Places, seconds: u32, out: &dyn Sink) -> Result<(), Failure> {
    places.require_helpers()?;
    places.open_library()?;
    super::look(places).await?;
    out.emit(Event::Preparing { app_id: APP });
    let mut session = Some(super::begin(places, out).await?);
    let locations = super::engine_locations(places);
    let files = packs::offers().runtime.place(places).join("world");
    let ended = async {
        let failed = |reason: String| Failure::engine(LAUNCH_FAILED, reason);
        let launch = world::launch(&locations, &files, seconds);
        let sessions = tokio::select! {
            launched = launch => launched.map_err(|failure| failed(failure.to_string()))?,
            event = never(&mut session, out) => event,
        };
        let mut state = sessions.state();
        let mut running = false;
        loop {
            let last: &State<Gog> = &state;
            if let Some(active) = last.active.as_ref().filter(|active| active.phase == Phase::Running && !running) {
                running = true;
                out.emit(Event::Running { app_id: APP, pid: None, session_id: Some(active.id.clone()) });
            }
            if last.active.is_none() {
                let Some(last) = &last.last else { return Err(failed("it did not start".into())) };
                let played = last.played.as_ref();
                out.emit(Event::Exited {
                    app_id: APP,
                    session_id: Some(last.id.clone()),
                    frames: None,
                    exit_code: played.and_then(|played| played.exit_code),
                    exit_signal: played.and_then(|played| played.exit_signal),
                    seconds: None,
                    ended_by_request: false,
                });
                return Ok(());
            }
            tokio::select! {
                now = sessions.changed(state.revision) => state = now,
                event = crate::steam::told(&mut session) => out.emit(event),
            }
        }
    }
    .await;
    if let Some(session) = session {
        session.end(out).await;
    }
    ended
}

/// Passes on what the session tells while something else is waited for.
async fn never<T>(session: &mut Option<super::Session>, out: &dyn Sink) -> T {
    loop {
        let event = crate::steam::told(session).await;
        out.emit(event);
    }
}

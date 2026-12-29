//! `vr try`: Obelisk's own small world on the headset, by the way every game
//! goes, without Steam, an account or a game.
use super::{packs, session::Stops};
use crate::{
    arguments::Shown,
    events::{Event, Sink},
    failure::{Failure, LAUNCH_FAILED},
    places::Places,
};
use game_runtime::{supervisor::Phase, vr::world};

/// It is no app of Steam's.
const APP: u32 = 0;

pub async fn show(places: &Places, seconds: u32, shown: Shown, out: &dyn Sink) -> Result<(), Failure> {
    places.require_helpers()?;
    places.open_library()?;
    let mut stops = Stops::new()?;
    super::look(places, shown.link, &mut stops).await?;
    out.emit(Event::Preparing { app_id: APP });
    let mut session = Some(super::begin(places, shown, &mut stops, out).await?);
    let locations = super::engine_locations(places);
    let files = packs::offers().runtime.place(places).join("world");
    let ended = async {
        let failed = |failure: game_runtime::sessions::Failure| Failure::engine(LAUNCH_FAILED, failure.to_string());
        let (sessions, mut playing) = world::launch(&locations, &files, seconds).await.map_err(failed)?;
        let mut revision = 0;
        let (mut started, mut running) = (false, false);
        loop {
            tokio::select! {
                now = sessions.changed(revision) => {
                    revision = now.revision;
                    if let Some(headset) = &mut session
                        && now.active.as_ref().is_some_and(|active| active.observed)
                        && !started
                    {
                        started = true;
                        headset.started().await;
                    }
                    if let Some(active) = now.active.filter(|active| active.phase == Phase::Running && !running) {
                        running = true;
                        stops.hold(false);
                        out.emit(Event::Running { app_id: APP, pid: None, session_id: Some(active.id) });
                    }
                }
                event = crate::steam::told(&mut session) => out.emit(event),
                () = stops.asked(), if stops.holds() => {
                    let over = async {
                        let mut state = sessions.state();
                        while let Some(active) = state.active {
                            let its = sessions.clone();
                            let _ = tokio::task::spawn_blocking(move || its.force_quit(&active.id)).await;
                            state = sessions.changed(state.revision).await;
                        }
                    };
                    let _ = tokio::time::timeout(crate::steam::GIVEN_UP, over).await;
                    return Err(super::given_up());
                }
                over = &mut playing => {
                    over.map_err(failed)?;
                    break;
                }
            }
        }
        let last = sessions.state().last;
        let played = last.as_ref().and_then(|last| last.played.as_ref());
        out.emit(Event::Exited {
            app_id: APP,
            session_id: last.as_ref().map(|last| last.id.clone()),
            // (counted in a game's window, and this one has none)
            frames: None,
            exit_code: played.and_then(|played| played.exit_code),
            exit_signal: played.and_then(|played| played.exit_signal),
            seconds: played.map(|played| played.seconds),
            ended_by_request: played.is_some_and(|played| played.ended_by_obelisk),
        });
        Ok(())
    }
    .await;
    if let Some(session) = session {
        session.end(out).await;
    }
    ended
}

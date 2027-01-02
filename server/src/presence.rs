//! Where everybody's agents are at work. Only in memory: nobody needs to know tomorrow.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use axum::Json;
use axum::extract::State;
use rusqlite::Transaction;
use shared::api::{
    CLAIM_LASTS, LONGEST_DOING, LONGEST_NAME, MOST_AGENTS, PRESENT, PersonAt, Presence,
    Present, Role,
};

use crate::api::{Answer, Content, Fault};
use crate::app::{App, Token};
use crate::{days, db};

/// By person: when they last said something, and what.
#[derive(Default)]
pub struct Everybody(Mutex<BTreeMap<String, (u64, Present)>>);

impl Everybody {
    fn tell(&self, person: &str, here: Present, now: u64) {
        let mut people = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        people.insert(person.to_owned(), (now, here));
    }

    pub fn forget(&self, person: &str) {
        let mut people = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        people.remove(person);
    }

    fn list(&self, now: u64) -> Vec<PersonAt> {
        let mut people = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        people.retain(|_, (said, _)| now <= *said + PRESENT);
        let person = |(name, (_, here)): (&String, &(u64, Present))| PersonAt {
            name: name.clone(),
            agents: here.agents.clone(),
            totals: here.totals.clone(),
        };
        people.iter().map(person).collect()
    }
}

fn check(Present { agents, totals }: &Present) -> Result<(), Fault> {
    if agents.len() > MOST_AGENTS {
        return Err(Fault::bad_request(format!(
            "At most {MOST_AGENTS} agents of one person are shown."
        )));
    }
    if !totals.is_empty() && totals.len() != agents.len() {
        return Err(Fault::bad_request("`totals` needs one entry for each agent, or none at all."));
    }
    for agent in agents {
        for (text, most) in [(&agent.name, LONGEST_NAME), (&agent.doing, LONGEST_DOING)] {
            if text.chars().count() > most || text.chars().any(char::is_control) {
                return Err(Fault::bad_request(format!(
                    "The name of an agent has at most {LONGEST_NAME} characters and what it does at most {LONGEST_DOING}, \
                     without control characters."
                )));
            }
        }
        let numbers = agent.at.iter().chain(agent.eye.iter().flatten());
        let mut numbers = numbers.chain(&agent.fov).chain(&agent.above);
        if !numbers.all(|n| n.is_finite()) {
            return Err(Fault::bad_request("A place needs finite numbers."));
        }
    }
    Ok(())
}

/// A claim that is over counts as a change from the first time that anybody asks.
fn answer(app: &App, tx: &Transaction, now: u64) -> Result<Json<Presence>, Fault> {
    let until = app.ends.now(tx, now)?;
    Ok(Json(Presence {
        changed: db::changed(tx)?,
        feedback: db::feedback_changed(tx)?,
        signs: db::signs_changed(tx)?,
        now,
        until,
        people: app.present.list(now),
    }))
}

pub async fn look(State(app): State<App>, token: Token) -> Answer<Presence> {
    let share = app.clone();
    app.change_as(token, Role::Viewer, move |tx, _, now| {
        answer(&share, tx, now)
    })
    .await
}

pub async fn tell(
    State(app): State<App>,
    token: Token,
    Content(here): Content<Present>,
) -> Answer<Presence> {
    let share = app.clone();
    app.change_as(token, Role::Viewer, move |tx, caller, now| {
        check(&here)?;
        share.ends.now(tx, now)?;
        // An agent that did nothing for an hour keeps nothing, and neither does who may not publish any more.
        if let Some(idle) = here.agents.iter().map(|a| u64::from(a.idle)).min()
            && idle < CLAIM_LASTS
        {
            days::count(tx, &caller.name, now.saturating_sub(idle), 0, 0)?;
            if caller.role >= Role::Member {
                share.ends.at_work(tx, &caller.name, idle, now)?;
            }
        }
        // While the database is locked, so that somebody who is just being removed does not come back.
        share.present.tell(&caller.name, here, now);
        answer(&share, tx, now)
    })
    .await
}

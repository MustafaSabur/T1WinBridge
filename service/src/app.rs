//! The app: which page comes next, what it says, and what its buttons do. Everything
//! slow runs on a thread of its own. `window.rs` only shows the page.
use crate::{
    account::Wide,
    enroll::{DAMAGED, LISTED, Stage},
    owner::Done,
    people::{Account, fingers, trouble},
    tile::Tile,
    wire::{self, Facts, Finger},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};
use t1_windows::biometric::{EACH, FINGERS, PEOPLE};

const STOPPING: &str = "Stopping";
/// It worked, but there is something to know.
pub type Warning = Option<String>;
/// What the app needs from the service, Windows and the T1. `who` is always a SID.
pub trait Desk: Send + Sync + 'static {
    /// The account that is signed in.
    fn me(&self) -> Done<String>;
    fn facts(&self) -> Done<Facts>;
    /// `None` if Windows no longer knows it.
    fn account(&self, who: &str) -> Option<Account>;
    /// Everyone who can sign in to this PC.
    fn accounts(&self) -> Vec<Account>;
    /// Reads the registry only, so it may be asked at any time.
    fn tile(&self) -> Tile;
    fn set_tile(&self, want: Tile) -> Done;
    /// The moment of the last completed sign-in by finger.
    fn last_sign_in(&self) -> Option<String>;
    fn enroll(
        &self,
        finger: &Finger,
        stop: &dyn Fn() -> bool,
        show: &mut dyn FnMut(Stage),
        level: &mut dyn FnMut(u8),
    ) -> Done<Warning>;
    fn repair(&self) -> Done<Warning>;
    fn set_password(&self, who: &str, typed: &Wide) -> Done;
    fn remove(&self, who: &str) -> Done;
    fn remove_finger(&self, finger: &Finger) -> Done;
    fn lock(&self);
}
/// How someone got to a page about a person. That is also the way back.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
enum Way {
    /// It came by itself, because something is missing.
    Itself,
    /// From the page that says that Touch ID is on.
    First,
    /// From the page People, or from their own page if they were listed there already.
    People,
}
/// Whom a page is about.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Who {
    sid: String,
    /// What to call them. `None`: it is the person who is signed in.
    other: Option<String>,
    /// It is a Microsoft account.
    online: bool,
    /// How many of their fingers were saved when they were chosen.
    fingers: u8,
    way: Way,
}
impl Who {
    /// The words are for that person, who stands next to the one who is signed in.
    fn told(&self, words: &str) -> String {
        match &self.other {
            Some(name) => format!("{name}:\n{words}"),
            None => words.into(),
        }
    }
    /// The button for someone who does not go on. `words` is for a page that came by itself.
    fn leave(&self, words: &'static str) -> Button {
        match (self.way, self.fingers) {
            (Way::Itself, _) => (words, Action::Close),
            (Way::First, _) => ("Cancel", Action::Refresh),
            (Way::People, 0) => ("Cancel", Action::People),
            (Way::People, _) => ("Cancel", Action::Person),
        }
    }
    fn finger(&self, number: u8) -> Finger {
        Finger {
            who: self.sid.clone(),
            number,
        }
    }
    /// The page to show when it is done.
    fn goal(&self) -> Goal {
        match (self.way, self.fingers) {
            (Way::Itself, _) => Goal::Next,
            (_, 0) => Goal::People,
            _ => Goal::Person(self.sid.clone()),
        }
    }
}
/// What to show after a look at how things are now. If something is missing for the person who is
/// signed in, that comes first.
pub enum Goal {
    Next,
    People,
    /// The page of the person with this SID. If they are gone, it is the page People.
    Person(String),
}
/// Someone with a saved finger.
pub struct Person {
    who: Who,
    account: Option<Account>,
    saved: wire::Person,
}
pub struct Found {
    me: String,
    /// The person who is signed in has a Microsoft account.
    online: bool,
    linked: bool,
    people: Vec<Person>,
    tile: Tile,
    signed_in: Option<String>,
}
const UNKNOWN: &str = "Unknown account";
fn look(desk: &dyn Desk) -> Done<Found> {
    let facts = desk.facts()?;
    let me = desk.me()?;
    let person = |saved: wire::Person| {
        let account = desk.account(&saved.sid);
        let name = || account.as_ref().map_or(UNKNOWN.into(), Account::shown);
        let who = Who {
            sid: saved.sid.clone(),
            other: (saved.sid != me).then(name),
            online: account.as_ref().is_some_and(|one| one.online),
            fingers: saved.fingers,
            way: Way::People,
        };
        Person {
            who,
            account,
            saved,
        }
    };
    let people = facts.people.ok_or(DAMAGED)?;
    Ok(Found {
        linked: facts.linked,
        people: people.into_iter().map(person).collect(),
        tile: desk.tile(),
        signed_in: desk.last_sign_in(),
        online: desk.account(&me).is_some_and(|one| one.online),
        me,
    })
}
/// What a thread has to tell.
pub enum News {
    Found(Done<Found>, Goal),
    /// These can be added.
    Accounts(Vec<Account>),
    Stage(Stage),
    Level(u8),
    Enrolled(Who, Done<Warning>),
    Repaired(Done<Warning>),
    Stored(Who, Done),
    /// This person, or one of their fingers.
    Removed(Who, Done),
    /// The sign-in screen was changed to this.
    Changed(Tile, Done),
    Looked(Option<String>),
}
/// Hands news to the window's own thread.
pub type Post = Arc<dyn Fn(News) + Send + Sync>;

#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum Page {
    Busy(&'static str),
    Trouble(String),
    /// It worked, but read this first. If there is a person, their password is next, or their page.
    Notice(String, Option<Who>),
    /// This person, or one of their fingers, could not be removed.
    Stuck(Who, String),
    Finger(Who, Option<String>),
    Saving(Stage, u8),
    Relink(Option<String>),
    Password(Who, Option<String>),
    Try,
    Keep,
    On,
    Off,
    /// Off, and something else is still missing.
    TakenOff,
    People,
    /// One of them, with all that can be done for them.
    Person(Who),
    Choose(Vec<Account>),
    /// Someone was added, and has never signed in by finger.
    Added(Who),
    Remove(Who),
    /// Which of their two fingers goes?
    Fingers(Who),
    /// There is nobody else, so they cannot be removed.
    Only(Who),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Refresh,
    Enroll,
    Stop,
    Repair,
    /// Store what was typed.
    Save,
    Lock,
    TurnOn,
    TurnOff,
    /// After a notice.
    GoOn,
    People,
    /// Show who can be added.
    Add,
    /// This and the next one are for the chosen line of the list.
    Choose,
    Open,
    /// Back to the page of the person that this page is about.
    Person,
    /// All these are for that person. Without one, it is the person who is signed in.
    AddFinger,
    NewPassword,
    Remove,
    /// They really should be removed.
    Delete,
    /// Show their two fingers.
    Fingers,
    /// The finger in the chosen line of the list goes.
    DeleteFinger,
    Close,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picture {
    Icon,
    /// The fingerprint mark, filled up to this percentage.
    Level(u8),
}
/// A line of the list: a name, and what to know about it.
#[derive(Clone, PartialEq, Eq)]
pub struct Row {
    pub name: String,
    pub about: String,
}
impl Row {
    fn new(account: Option<&Account>, about: &[&str]) -> Self {
        let (name, second) = match account {
            None => (UNKNOWN, ""),
            Some(one) if one.full.is_empty() || one.full == one.name => (one.name.as_str(), ""),
            Some(one) => (one.full.as_str(), one.name.as_str()),
        };
        let mut about = [&[second], about].concat();
        about.retain(|words| !words.is_empty());
        Self {
            name: name.into(),
            about: about.join(", "),
        }
    }
}
pub type Button = (&'static str, Action);
#[derive(Clone, PartialEq, Eq)]
pub struct View {
    pub heading: String,
    pub text: String,
    pub picture: Picture,
    /// Show the password field.
    pub input: bool,
    /// Show these lines to choose from. It starts with the first one.
    pub list: Vec<Row>,
    /// The first one is the default button.
    pub buttons: Vec<Button>,
}
impl View {
    /// The Escape key does the same as the button that leads away.
    pub fn escape(&self) -> Option<Action> {
        let away = |label| matches!(label, "Cancel" | "Back" | "Not now" | "Close");
        let button = self.buttons.iter().find(|(label, _)| away(*label));
        button.map(|(_, action)| *action)
    }
}
const CLOSE: Button = ("Close", Action::Close);
const BACK: Button = ("Back", Action::People);
const ADD_FINGER: Button = ("Add a finger", Action::AddFinger);
fn kind(account: &Account) -> &'static str {
    if account.online {
        "Microsoft account"
    } else {
        ""
    }
}
/// Is there a place for a second finger of this person? Two people with two fingers each leave one
/// place for a third person, if the T1 takes all five.
fn room(people: &[Person], who: &str) -> bool {
    let all: usize = people
        .iter()
        .map(|one| usize::from(one.saved.fingers))
        .sum();
    let one = people.iter().find(|one| one.who.sid == who);
    all < FINGERS && one.is_some_and(|one| usize::from(one.saved.fingers) < EACH)
}
/// Does it matter to anybody but the person who is signed in?
fn others(people: &[Person]) -> bool {
    people.iter().any(|one| one.who.other.is_some())
}
fn turn_off(people: &[Person]) -> Button {
    // After an error it is not known who they are.
    let words = if people.is_empty() || others(people) {
        "Turn off for all"
    } else {
        "Turn off"
    };
    (words, Action::TurnOff)
}
impl Page {
    fn view(&self, people: &[Person]) -> View {
        let view = |heading: &str, text: &str, buttons: &[Button]| View {
            heading: heading.into(),
            text: text.into(),
            picture: Picture::Icon,
            input: false,
            list: Vec::new(),
            buttons: buttons.to_vec(),
        };
        let failed = |why: &str, again: Action, leave: Button| {
            view("That did not work", why, &[("Try again", again), leave])
        };
        let others = others(people);
        match self {
            Self::Busy(STOPPING) => view(
                STOPPING,
                "The sensor is put back to normal first. This can take half a minute.",
                &[],
            ),
            Self::Busy(words) => view(words, "", &[]),
            Self::Trouble(why) => failed(why, Action::Refresh, CLOSE),
            Self::Notice(words, _) => view(
                "One thing first",
                words,
                &[("Continue", Action::GoOn), CLOSE],
            ),
            Self::Stuck(_, why) => view("That did not work", why, &[("Back", Action::Person)]),
            // It opens the account of this person, and no password is asked for it. So say whose
            // finger it has to be.
            Self::Finger(who, None) if who.fingers > 0 => {
                let (heading, whose) = if who.other.is_some() {
                    ("Save a second finger", "")
                } else {
                    (
                        "Save your second finger",
                        "It opens your account, like the first one. For someone else, go back and \
                         choose People.\n\n",
                    )
                };
                let text = format!(
                    "{whose}Touch the sensor once with the new finger, so that it can tell the two \
                     apart. After that, touch and lift again and again until the picture is \
                     full.\n\n\
                     Do not press the sensor. That puts the Mac to sleep."
                );
                let buttons = [("Start", Action::Enroll), who.leave("Not now")];
                view(heading, &who.told(&text), &buttons)
            }
            Self::Finger(who, None) => view(
                if who.other.is_some() {
                    "Save a finger"
                } else {
                    "Save your finger"
                },
                &who.told(
                    "Touch the Touch ID sensor lightly, lift your finger, and repeat until the \
                     picture is full. The Touch Bar can go dark for a moment first.\n\n\
                     Do not press the sensor. That puts the Mac to sleep.",
                ),
                &[("Start", Action::Enroll), who.leave("Not now")],
            ),
            Self::Finger(who, Some(why)) => failed(why, Action::Enroll, who.leave("Close")),
            Self::Saving(stage, level) => {
                let (heading, text) = match stage {
                    Stage::Linking => (
                        "Connecting the sensor",
                        "Do not touch it yet. The Touch Bar goes dark for a moment. This can \
                         take half a minute, and is needed only once.",
                    ),
                    Stage::Preparing => (
                        "Getting the sensor ready",
                        "Do not touch it yet. This takes a few seconds.",
                    ),
                    Stage::Removing => (
                        "Taking an old finger out",
                        "Do not touch the sensor yet. This takes a few seconds.",
                    ),
                    Stage::Known => (
                        "Touch the sensor once",
                        "Use the new finger, to see that it is not saved already.",
                    ),
                    Stage::Touch => (
                        "Touch and lift, again and again",
                        "Keep to the same finger, each time at a slightly different angle.\n\n\
                         Touch lightly, do not press.",
                    ),
                    Stage::Saving => ("Saving", "Leave your finger off the sensor."),
                    Stage::Wait => (
                        "Almost there",
                        "Leave your finger off the sensor. One more touch follows.",
                    ),
                    Stage::Check => (
                        "Touch it once more",
                        "Use the same finger, to check that it is recognized.",
                    ),
                    Stage::Again => ("Not recognized", "Lift your finger, and try again."),
                    Stage::Restoring => (
                        "Almost done",
                        "The sensor is put back to normal. This can take 20 seconds.",
                    ),
                };
                let waits = matches!(
                    stage,
                    Stage::Linking
                        | Stage::Preparing
                        | Stage::Known
                        | Stage::Touch
                        | Stage::Check
                        | Stage::Again
                );
                let cancel = [("Cancel", Action::Stop)];
                View {
                    picture: Picture::Level(match stage {
                        Stage::Linking | Stage::Preparing | Stage::Removing | Stage::Known => 0,
                        Stage::Touch => *level,
                        _ => 100,
                    }),
                    ..view(heading, text, if waits { &cancel } else { &[] })
                }
            }
            Self::Relink(None) => view(
                "Connect the sensor again",
                "Windows gave it to another driver. This can happen after you install other \
                 USB software, for example for a phone.\n\n\
                 The Touch Bar can go dark for a moment. All saved fingers stay.",
                &[("Connect", Action::Repair), ("Not now", Action::Close)],
            ),
            Self::Relink(Some(why)) => failed(why, Action::Repair, CLOSE),
            Self::Password(who, why) => View {
                input: true,
                ..view(
                    "Type your Windows password",
                    &match why {
                        Some(why) => {
                            let words = who.told("Type your password, not your PIN.");
                            format!("{why}\n\n{words}")
                        }
                        None if who.online => who.told(
                            "Windows needs the password of your Microsoft account to sign you \
                             in, not your PIN. The Mac must be online now.\n\n\
                             It is stored encrypted on this PC. An administrator can still get \
                             it, and so can someone who has your disk, if the disk is not \
                             encrypted. The same password opens your mail and files online. A \
                             local account with a password of its own is safer.",
                        ),
                        None => who.told(
                            "Windows needs it to sign you in. Type the password, not your PIN.\n\n\
                             It is stored encrypted on this PC. An administrator can still get \
                             it, and so can someone who has your disk, if the disk is not \
                             encrypted. So use a password that you use nowhere else.",
                        ),
                    },
                    &[("Save", Action::Save), who.leave("Not now")],
                )
            },
            Self::Try => view(
                "Try it on the lock screen",
                "Lock the screen, choose Sign-in options, and then the fingerprint. Next time \
                 it is chosen already. Wait for \u{201c}Touch the sensor\u{201d}, and touch it \
                 lightly.\n\n\
                 Does it not work? Use your password or PIN. If the screen hangs, hold the \
                 power button until the Mac is off. After a restart, Touch ID is off the \
                 screen again.",
                &[
                    ("Lock now", Action::Lock),
                    ("People", Action::People),
                    ("Not now", Action::Close),
                ],
            ),
            Self::Keep => view(
                "It works",
                "Touch ID signed you in. Do you want to keep it on the sign-in screen?\n\n\
                 Your password and PIN always stay available.",
                &[("Keep it", Action::TurnOn), ("Not now", Action::TurnOff)],
            ),
            Self::On => {
                let who = if others {
                    "Everyone with a password saved under People"
                } else {
                    "You"
                };
                let text = format!(
                    "{who} can use it on the lock screen and the sign-in screen.\n\n\
                     New Windows password? Save it under People too."
                );
                let mut buttons = vec![("People", Action::People), turn_off(people)];
                let mine = people.iter().find(|one| one.who.other.is_none());
                if mine.is_some_and(|me| room(people, &me.who.sid)) {
                    buttons.insert(0, ADD_FINGER);
                    buttons.push(CLOSE);
                } else {
                    buttons.insert(0, CLOSE);
                }
                view("Touch ID is on", &text, &buttons)
            }
            Self::Off => {
                let (what, on) = if others {
                    ("All fingers and passwords", "Turn on for all")
                } else {
                    ("Your fingers and your password", "Turn on")
                };
                let text = format!(
                    "{what} are still saved.\n\n\
                     To remove everything, go to Windows Settings > Apps."
                );
                let buttons = [(on, Action::TurnOn), ("People", Action::People), CLOSE];
                view("Touch ID is off", &text, &buttons)
            }
            Self::TakenOff => view(
                "Touch ID is off",
                "It is no longer on the sign-in screen. Passwords and PINs work as before.",
                &[("Continue", Action::Refresh), CLOSE],
            ),
            Self::People => {
                let full = people.len() >= PEOPLE;
                let mut buttons = vec![
                    ("Open", Action::Open),
                    ("Add a person", Action::Add),
                    ("Back", Action::Refresh),
                ];
                buttons.retain(|(_, action)| *action != Action::Add || !full);
                let row = |one: &Person| {
                    let account = one.account.as_ref();
                    let about = [fingers(one.saved.fingers), trouble(&one.saved, account)];
                    Row::new(account, &about)
                };
                let text = if full {
                    "Three people is the most. Open one to change or remove them."
                } else {
                    "Up to three people, with up to two fingers each."
                };
                View {
                    list: people.iter().map(row).collect(),
                    ..view("People", text, &buttons)
                }
            }
            Self::Person(who) => {
                let Some(one) = people.iter().find(|one| one.who.sid == who.sid) else {
                    return view(UNKNOWN, "", &[BACK]);
                };
                let two = usize::from(one.saved.fingers) >= EACH;
                let gone = one.account.is_none();
                let more = !gone && room(people, &who.sid);
                let missing = match trouble(&one.saved, one.account.as_ref()) {
                    "" => "",
                    _ if gone && people.len() > 1 => {
                        "Windows does not know this account any more. You can remove it here."
                    }
                    _ if gone => {
                        "Windows does not know this account any more. Add another person first. \
                         Then you can remove it here."
                    }
                    _ if one.saved.password => {
                        "Windows no longer accepts the saved password. Choose Change password.\n\n"
                    }
                    _ => "The Windows password is still missing. Touch ID needs it.\n\n",
                };
                let about = if gone {
                    ""
                } else if two {
                    "Two fingers is the most for one person. To save another one, remove one of \
                     them first."
                } else if more {
                    "A second finger helps when the first one is wet or has a cut.\n\n\
                     To replace a finger, add the new one, and then remove the old one."
                } else {
                    "There is no room for a second finger. Five is the most for all people \
                     together. To make room, remove a finger of someone who has two."
                };
                let mut buttons = vec![
                    ADD_FINGER,
                    if one.saved.password {
                        ("Change password", Action::NewPassword)
                    } else {
                        ("Add password", Action::NewPassword)
                    },
                    ("Remove a finger", Action::Fingers),
                    ("Remove person", Action::Remove),
                    BACK,
                ];
                buttons.retain(|(_, action)| match action {
                    Action::AddFinger => more,
                    Action::NewPassword => !gone,
                    Action::Fingers => two && !gone,
                    _ => true,
                });
                // What is missing comes first.
                if more && !missing.is_empty() {
                    buttons.swap(0, 1);
                }
                let heading = if two {
                    "Two fingers are saved"
                } else {
                    "One finger is saved"
                };
                let text = format!("{missing}{about}");
                view(heading, &who.told(&text), &buttons)
            }
            // Cancel comes first here too.
            Self::Fingers(who) => {
                let row = |(number, when): (u8, &str)| Row {
                    name: format!("Finger {number}"),
                    about: match &who.other {
                        Some(name) => format!("{when}, {name}"),
                        None => when.into(),
                    },
                };
                View {
                    list: [(1, "saved first"), (2, "saved last")].map(row).into(),
                    ..view(
                        "Remove which finger?",
                        "The other one stays, and so does the password.",
                        &[("Cancel", Action::Person), ("Remove", Action::DeleteFinger)],
                    )
                }
            }
            Self::Choose(accounts) if accounts.is_empty() => view(
                "No other account",
                "Everyone with an account on this Mac is listed already.\n\n\
                 To make another account, go to Windows Settings > Accounts > Other users. Give \
                 it a password, because Touch ID needs one.",
                &[("Look again", Action::Add), BACK],
            ),
            Self::Choose(accounts) => View {
                list: accounts
                    .iter()
                    .map(|a| Row::new(Some(a), &[kind(a)]))
                    .collect(),
                ..view(
                    "Who do you want to add?",
                    "That person has to be here. They touch the sensor, and type their own \
                     Windows password.",
                    &[("Next", Action::Choose), BACK],
                )
            },
            Self::Added(who) => view(
                "This is how to sign in",
                &who.told(
                    "Choose your name on the sign-in screen, then Sign-in options, and then the \
                     fingerprint. Next time it is chosen already.\n\n\
                     Wait for \u{201c}Touch the sensor\u{201d}, and touch it lightly.",
                ),
                &[BACK],
            ),
            Self::Only(who) => {
                let mut all = people.iter().filter(|one| one.who.sid == who.sid);
                let finger = if all.any(|one| one.account.is_none()) {
                    ""
                } else if usize::from(who.fingers) < EACH {
                    "\n\nTo use another finger, add it first. Then remove the old one."
                } else {
                    "\n\nTo use another finger, remove one of the two first. Then add the new one."
                };
                let text = format!(
                    "Add another person first. Then you can remove this one.\n\n\
                     To remove everything, go to Windows Settings > Apps.{finger}"
                );
                let buttons = [("Back", Action::Person)];
                view("This is the only person", &text, &buttons)
            }
            // Cancel comes first, so that pressing Enter twice removes nobody.
            Self::Remove(who) => {
                let (heading, text) = match &who.other {
                    Some(name) => (
                        "Remove this person?",
                        format!(
                            "{name}\n\nTheir fingers and their password are deleted from this \
                             program. Nothing else changes."
                        ),
                    ),
                    None => (
                        "Remove yourself?",
                        "Your fingers and your password are deleted from this program. You sign \
                         in with your password or PIN again.\n\nNothing changes for the others."
                            .into(),
                    ),
                };
                let buttons = [("Cancel", Action::Person), ("Remove", Action::Delete)];
                view(heading, &text, &buttons)
            }
        }
    }
}
/// The first step that is still missing for the person who is signed in. What the others
/// need is on the page People.
fn next(found: &Found) -> Page {
    let mine = found.people.iter().find(|one| one.who.sid == found.me);
    let me = || Who {
        sid: found.me.clone(),
        other: None,
        online: found.online,
        fingers: mine.map_or(0, |one| one.saved.fingers),
        way: Way::Itself,
    };
    // Whoever looks after it for others needs no finger.
    if found.people.is_empty() {
        Page::Finger(me(), None)
    } else if !found.linked {
        Page::Relink(None)
    } else if mine.is_some_and(|one| !one.saved.password) {
        Page::Password(me(), None)
    } else if mine.is_some_and(|one| one.saved.refused) {
        let why = "Windows no longer accepts the saved password.";
        Page::Password(me(), Some(why.into()))
    } else {
        match found.tile {
            Tile::On => Page::On,
            Tile::Off if found.signed_in.is_some() => Page::Off,
            Tile::Off | Tile::Trial => Page::Try,
        }
    }
}

pub struct App {
    desk: Arc<dyn Desk>,
    post: Post,
    page: Page,
    /// The signed-in account.
    me: String,
    /// The page People shows them in this order.
    people: Vec<Person>,
    stop: Arc<AtomicBool>,
    /// The T1 is switched. The app must not end now.
    switched: bool,
    closing: bool,
    /// Touch ID is on the sign-in screen.
    on: bool,
    /// Nothing is missing for the person who is signed in.
    complete: bool,
    /// The last sign-in from before this try.
    since: Option<String>,
    looking: bool,
}
impl App {
    pub fn new(desk: Arc<dyn Desk>, post: Post) -> Self {
        let mut this = Self {
            desk,
            post,
            page: Page::Busy("One moment"),
            me: String::new(),
            people: Vec::new(),
            stop: Arc::default(),
            switched: false,
            closing: false,
            on: false,
            complete: false,
            since: None,
            looking: false,
        };
        this.load(Goal::Next);
        this
    }
    pub fn view(&self) -> View {
        let mut view = self.page.view(&self.people);
        // Something is missing or broken. Whoever does not want to deal with it now must
        // still be able to take Touch ID off the sign-in screen. Not while the T1 is in use:
        // then the way out is Cancel.
        let wanted = self.on && !self.complete && !self.switched;
        if wanted && !view.buttons.is_empty() && view.buttons.len() < 3 {
            view.buttons.push(turn_off(&self.people));
        }
        view
    }
    fn work(&self, job: impl FnOnce(&dyn Desk, &Post) -> News + Send + 'static) {
        let (desk, post) = (self.desk.clone(), self.post.clone());
        thread::spawn(move || post(job(desk.as_ref(), &post)));
    }
    /// See how things are now. Then show the wanted page, or the step that is missing.
    fn load(&mut self, goal: Goal) {
        self.page = Page::Busy("One moment");
        self.work(move |desk, _| News::Found(look(desk), goal));
    }
    /// The finger of this person is saved. Without anybody, see what is missing.
    fn go_on(&mut self, next: Option<Who>) {
        match next {
            Some(who) if who.fingers == 0 => self.page = Page::Password(who, None),
            Some(who) => self.load(who.goal()),
            None => self.load(Goal::Next),
        }
    }
    /// The page People shows somebody in this line.
    fn line(&self, row: usize) -> Option<&Person> {
        self.people.get(row).filter(|_| self.page == Page::People)
    }
    /// The person that this page is about, if there is something to do for them.
    fn person(&self) -> Option<&Person> {
        let find = |who: &Who| self.people.iter().find(|one| one.who.sid == who.sid);
        match &self.page {
            Page::Person(who) => find(who),
            Page::On => self.people.iter().find(|one| one.who.other.is_none()),
            _ => None,
        }
    }
    /// A button was pressed. `row` is the chosen line of the list. False means that the window
    /// can close.
    #[must_use]
    pub fn press(&mut self, action: Action, typed: Option<Wide>, row: usize) -> bool {
        if action == Action::Close {
            return self.close();
        }
        self.act(action, typed, row);
        true
    }
    fn act(&mut self, action: Action, typed: Option<Wide>, row: usize) {
        match action {
            Action::Refresh => self.load(Goal::Next),
            Action::People => self.load(Goal::People),
            Action::Open => {
                if let Some(one) = self.line(row) {
                    self.page = Page::Person(one.who.clone());
                }
            }
            Action::Person => {
                if let Page::Finger(who, _)
                | Page::Password(who, _)
                | Page::Remove(who)
                | Page::Fingers(who)
                | Page::Stuck(who, _)
                | Page::Only(who) = &self.page
                {
                    self.load(who.goal());
                }
            }
            Action::AddFinger => {
                if let Some(one) = self.person() {
                    let mut who = one.who.clone();
                    if self.page == Page::On {
                        who.way = Way::First;
                    }
                    self.page = Page::Finger(who, None);
                }
            }
            Action::Enroll => {
                let Page::Finger(who, _) = &self.page else {
                    return;
                };
                let who = who.clone();
                self.switched = true;
                self.stop.store(false, Ordering::Release);
                self.page = Page::Saving(Stage::Preparing, 0);
                let stop = self.stop.clone();
                self.work(move |desk, post| {
                    let done = desk.enroll(
                        &who.finger(who.fingers + 1),
                        &|| stop.load(Ordering::Acquire),
                        &mut |stage| post(News::Stage(stage)),
                        &mut |percent| post(News::Level(percent)),
                    );
                    News::Enrolled(who, done)
                });
            }
            Action::Stop => {
                self.stop.store(true, Ordering::Release);
                self.page = Page::Busy(STOPPING);
            }
            Action::Repair => {
                self.switched = true;
                self.page = Page::Busy("Connecting the sensor");
                self.work(|desk, _| News::Repaired(desk.repair()));
            }
            Action::Save => {
                if let Page::Password(who, _) = &self.page
                    && let Some(typed) = typed
                {
                    let who = who.clone();
                    self.page = Page::Busy("Checking with Windows");
                    self.work(move |desk, _| {
                        let done = desk.set_password(&who.sid, &typed);
                        News::Stored(who, done)
                    });
                }
            }
            Action::Lock => self.work(|desk, _| {
                let done = match desk.tile() {
                    Tile::Off => desk.set_tile(Tile::Trial),
                    _ => Ok(()),
                };
                if done.is_ok() {
                    desk.lock();
                }
                News::Changed(Tile::Trial, done)
            }),
            Action::TurnOn | Action::TurnOff => {
                let want = match action {
                    Action::TurnOn => Tile::On,
                    _ => Tile::Off,
                };
                self.page = Page::Busy("One moment");
                self.work(move |desk, _| News::Changed(want, desk.set_tile(want)));
            }
            Action::GoOn => {
                if let Page::Notice(_, who) = &self.page {
                    let who = who.clone();
                    self.go_on(who);
                }
            }
            Action::Add => {
                let listed: Vec<_> = self.people.iter().map(|one| one.who.sid.clone()).collect();
                self.page = Page::Busy("One moment");
                self.work(move |desk, _| {
                    let mut all = desk.accounts();
                    all.retain(|one| !listed.contains(&one.sid));
                    News::Accounts(all)
                });
            }
            Action::Choose => {
                if let Page::Choose(accounts) = &self.page
                    && let Some(one) = accounts.get(row)
                {
                    let who = Who {
                        sid: one.sid.clone(),
                        other: (one.sid != self.me).then(|| one.shown()),
                        online: one.online,
                        fingers: 0,
                        way: Way::People,
                    };
                    self.page = Page::Finger(who, None);
                }
            }
            Action::NewPassword => {
                if let Some(one) = self.person() {
                    self.page = Page::Password(one.who.clone(), None);
                }
            }
            Action::Remove => {
                if let Some(one) = self.person() {
                    let who = one.who.clone();
                    self.page = if self.people.len() > 1 {
                        Page::Remove(who)
                    } else {
                        Page::Only(who)
                    };
                }
            }
            Action::Delete => {
                if let Page::Remove(who) = &self.page {
                    let who = who.clone();
                    self.page = Page::Busy("One moment");
                    self.work(move |desk, _| {
                        let done = desk.remove(&who.sid);
                        News::Removed(who, done)
                    });
                }
            }
            Action::Fingers => {
                if let Page::Person(who) = &self.page {
                    self.page = Page::Fingers(who.clone());
                }
            }
            Action::DeleteFinger => {
                if let Page::Fingers(who) = &self.page
                    && row < EACH
                {
                    let who = who.clone();
                    self.page = Page::Busy("One moment");
                    self.work(move |desk, _| {
                        let done = desk.remove_finger(&who.finger(row as u8 + 1));
                        News::Removed(who, done)
                    });
                }
            }
            Action::Close => (),
        }
    }
    /// News from a thread. False means that the window can close.
    #[must_use]
    pub fn hear(&mut self, news: News) -> bool {
        match news {
            News::Found(Ok(found), goal) => {
                let page = next(&found);
                self.complete = matches!(page, Page::Try | Page::On | Page::Off);
                self.on = found.tile == Tile::On;
                self.page = match goal {
                    Goal::People if self.complete => Page::People,
                    Goal::Person(sid) if self.complete => {
                        // They can be gone meanwhile.
                        let one = found.people.iter().find(|one| one.who.sid == sid);
                        one.map_or(Page::People, |one| Page::Person(one.who.clone()))
                    }
                    _ => page,
                };
                self.since = found.signed_in;
                self.me = found.me;
                self.people = found.people;
            }
            News::Found(Err(why), _) => {
                self.complete = false;
                self.on = self.desk.tile() == Tile::On;
                self.page = Page::Trouble(why);
            }
            News::Accounts(all) => self.page = Page::Choose(all),
            // Late ones must not hide "Stopping".
            News::Stage(stage) => {
                if let Page::Saving(now, _) = &mut self.page {
                    *now = stage;
                }
            }
            News::Level(percent) => {
                if let Page::Saving(_, level) = &mut self.page {
                    *level = percent.min(100);
                }
            }
            News::Enrolled(who, done) => {
                // The last try saved it, but could not say so.
                let done = done.or_else(|why| if why == LISTED { Ok(None) } else { Err(why) });
                let next = (who.way != Way::Itself).then(|| who.clone());
                return self.returned(done, next, |why| Page::Finger(who, why));
            }
            News::Repaired(done) => return self.returned(done, None, Page::Relink),
            News::Stored(who, Ok(())) => {
                let same = |one: &Person| one.who.sid == who.sid && one.saved.password;
                if who.way != Way::Itself && self.on && !self.people.iter().any(same) {
                    self.page = Page::Added(who);
                } else {
                    self.load(who.goal());
                }
            }
            News::Stored(who, Err(why)) => self.page = Page::Password(who, Some(why)),
            News::Removed(who, Ok(())) => self.load(who.goal()),
            News::Removed(who, Err(why)) => self.page = Page::Stuck(who, why),
            News::Changed(_, Err(why)) => self.page = Page::Trouble(why),
            News::Changed(Tile::On, Ok(())) => {
                self.on = true;
                self.page = Page::On;
            }
            News::Changed(Tile::Off, Ok(())) => {
                self.on = false;
                self.page = if self.complete {
                    Page::Off
                } else {
                    Page::TakenOff
                };
            }
            News::Changed(Tile::Trial, Ok(())) => (),
            News::Looked(last) => {
                self.looking = false;
                if self.page == Page::Try && last > self.since {
                    self.page = Page::Keep;
                }
            }
        }
        true
    }
    /// The T1 is back in its normal mode.
    fn returned(
        &mut self,
        done: Done<Warning>,
        next: Option<Who>,
        failed: impl FnOnce(Option<String>) -> Page,
    ) -> bool {
        self.switched = false;
        match done {
            Ok(None) => self.go_on(next),
            Ok(Some(words)) => self.page = Page::Notice(words, next),
            Err(why) => self.page = failed(Some(why)),
        }
        !self.closing
    }
    /// Called about once a second: did a finger sign the user in?
    pub fn tick(&mut self) {
        if self.page == Page::Try && !self.looking && self.desk.tile() == Tile::Trial {
            self.looking = true;
            self.work(|desk, _| News::Looked(desk.last_sign_in()));
        }
    }
    /// The window should close. True: not yet, the T1 comes back first.
    fn close(&mut self) -> bool {
        if self.switched {
            self.closing = true;
            self.act(Action::Stop, None, 0);
            return true;
        }
        // A try ends with the app that started it.
        if self.desk.tile() == Tile::Trial {
            let _ = self.desk.set_tile(Tile::Off);
        }
        false
    }
    /// Windows shuts down or signs the user out. True while the T1 is not back yet.
    pub fn hurry(&self) -> bool {
        self.stop.store(true, Ordering::Release);
        self.switched
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{
        Mutex, MutexGuard,
        mpsc::{Receiver, channel},
    };

    const LONG: &str = "Maximiliane Alexandra Magdalena von Hohenstein-Waldburg";
    /// Number 1 is signed in. Windows does not know number 9.
    fn sid(n: impl std::fmt::Display) -> String {
        format!("S-1-5-21-{n}")
    }
    fn account(n: u32) -> Option<Account> {
        let (name, full) = match n {
            1 => ("anna", ""),
            2 => ("ben", "Ben Example"),
            3 => ("maximiliane.hohenst", LONG),
            4 => ("dora", "Dora"),
            _ => return None,
        };
        Some(Account {
            sid: sid(n),
            name: name.into(),
            full: full.into(),
            online: n == 4,
        })
    }
    /// For each person a number, a plus if they have two fingers, and the flags of `wire::Facts`.
    fn facts(linked: bool, people: &[&str]) -> Done<Facts> {
        let mut text = format!("linked {}", u8::from(linked));
        for one in people {
            let (who, flags) = one.split_at(1);
            let fingers = 1 + flags.matches('+').count();
            let flags = flags.replace('+', "");
            text += &format!("\nperson {} {fingers} {flags}", sid(who));
        }
        Ok(Facts::decode(&text).unwrap())
    }
    struct Now {
        facts: Done<Facts>,
        tile: Tile,
        signed_in: Option<String>,
        accounts: Vec<Account>,
        /// Why nothing works.
        broken: Option<&'static str>,
        warning: Warning,
        calls: Vec<String>,
    }
    impl Now {
        fn people(&mut self) -> &mut Vec<wire::Person> {
            self.facts.as_mut().ok().unwrap().people.as_mut().unwrap()
        }
    }
    struct Fake(Mutex<Now>);
    impl Fake {
        fn done(&self, call: &str, then: impl FnOnce(&mut Now)) -> Done {
            let mut now = self.0.lock().unwrap();
            // The end of the SID is enough to see who it is.
            now.calls.push(call.replace(&sid(""), ""));
            if let Some(why) = now.broken {
                return Err(why.into());
            }
            then(&mut now);
            Ok(())
        }
        fn warned(&self, call: &str, then: impl FnOnce(&mut Now)) -> Done<Warning> {
            self.done(call, then)?;
            Ok(self.0.lock().unwrap().warning.clone())
        }
    }
    impl Desk for Fake {
        fn me(&self) -> Done<String> {
            Ok(sid(1))
        }
        fn facts(&self) -> Done<Facts> {
            self.0.lock().unwrap().facts.clone()
        }
        fn account(&self, who: &str) -> Option<Account> {
            (1..10).filter_map(account).find(|one| one.sid == who)
        }
        fn accounts(&self) -> Vec<Account> {
            self.0.lock().unwrap().accounts.clone()
        }
        fn tile(&self) -> Tile {
            self.0.lock().unwrap().tile
        }
        fn set_tile(&self, want: Tile) -> Done {
            self.done(&format!("{want:?}"), |now| now.tile = want)
        }
        fn last_sign_in(&self) -> Option<String> {
            self.0.lock().unwrap().signed_in.clone()
        }
        fn enroll(
            &self,
            finger: &Finger,
            stop: &dyn Fn() -> bool,
            show: &mut dyn FnMut(Stage),
            level: &mut dyn FnMut(u8),
        ) -> Done<Warning> {
            show(Stage::Touch);
            level(40);
            if self.0.lock().unwrap().broken == Some(REASON) {
                while !stop() {
                    thread::yield_now();
                }
            }
            let call = format!("enroll:{}.{}", finger.who, finger.number);
            self.warned(&call, |now| {
                now.facts.as_mut().ok().unwrap().linked = true;
                if finger.number > 1 {
                    let mut people = now.people().iter_mut();
                    let one = people.find(|one| one.sid == finger.who).unwrap();
                    one.fingers += 1;
                    assert_eq!(one.fingers, finger.number);
                    return;
                }
                now.people().push(wire::Person {
                    sid: finger.who.clone(),
                    fingers: 1,
                    password: false,
                    refused: false,
                });
            })
        }
        fn repair(&self) -> Done<Warning> {
            self.warned("repair", |now| {
                now.facts.as_mut().ok().unwrap().linked = true;
            })
        }
        fn set_password(&self, who: &str, typed: &Wide) -> Done {
            let text = String::from_utf16_lossy(typed.units());
            if text.is_empty() {
                return Err(REASON.into());
            }
            self.done(&format!("{who}={text}"), |now| {
                let mut people = now.people().iter_mut();
                let one = people.find(|one| one.sid == who).unwrap();
                one.password = true;
                one.refused = false;
            })
        }
        fn remove(&self, who: &str) -> Done {
            let call = format!("remove:{who}");
            self.done(&call, |now| now.people().retain(|one| one.sid != who))
        }
        fn remove_finger(&self, finger: &Finger) -> Done {
            let call = format!("remove:{}.{}", finger.who, finger.number);
            self.done(&call, |now| {
                let mut people = now.people().iter_mut();
                let one = people.find(|one| one.sid == finger.who).unwrap();
                assert!((1..=one.fingers).contains(&finger.number));
                one.fingers -= 1;
            })
        }
        fn lock(&self) {
            self.0.lock().unwrap().calls.push("lock".into());
        }
    }
    const REASON: &str = "simulated reason";
    struct Test {
        app: App,
        desk: Arc<Fake>,
        inbox: Receiver<News>,
    }
    impl Test {
        fn new(facts: Done<Facts>, tile: Tile) -> Self {
            let desk = Arc::new(Fake(Mutex::new(Now {
                facts,
                tile,
                signed_in: None,
                accounts: (1..5).filter_map(account).collect(),
                broken: None,
                warning: None,
                calls: Vec::new(),
            })));
            let (tx, inbox) = channel();
            let post: Post = Arc::new(move |news| drop(tx.send(news)));
            let app = App::new(desk.clone(), post);
            Self { app, desk, inbox }
        }
        /// It is on, and these people are listed.
        fn on(people: &[&str]) -> Self {
            let mut t = Self::new(facts(true, people), Tile::On);
            assert_eq!(t.settle(), Page::On);
            t
        }
        fn now(&self) -> MutexGuard<'_, Now> {
            self.desk.0.lock().unwrap()
        }
        /// Take one message from a thread.
        fn one(&mut self) -> bool {
            let news = self.inbox.recv().unwrap();
            self.app.hear(news)
        }
        /// Go on until the app waits for a person.
        fn settle(&mut self) -> Page {
            while matches!(self.app.page, Page::Busy(_) | Page::Saving(..)) {
                assert!(self.one());
            }
            self.app.page.clone()
        }
        fn press(&mut self, action: Action) -> Page {
            self.press_at(action, 0)
        }
        fn press_at(&mut self, action: Action, row: usize) -> Page {
            let shown = self.app.view().buttons;
            assert!(shown.iter().any(|(_, a)| *a == action), "{action:?}");
            assert!(self.app.press(action, None, row));
            self.settle()
        }
        fn save(&mut self, text: &str) -> Page {
            assert!(self.app.press(Action::Save, typed(text), 0));
            self.settle()
        }
        fn calls(&self) -> String {
            self.now().calls.join(" ")
        }
        fn labels(&self) -> Vec<&'static str> {
            let buttons = self.app.view().buttons;
            buttons.into_iter().map(|(label, _)| label).collect()
        }
        fn rows(&self) -> Vec<String> {
            let list = self.app.view().list;
            let row = |one: Row| format!("{}: {}", one.name, one.about);
            list.into_iter().map(row).collect()
        }
    }
    fn typed(text: &str) -> Option<Wide> {
        let units: Vec<u16> = text.encode_utf16().collect();
        Some(Wide::new(units.into_iter()))
    }
    /// Signed in, and without a finger.
    fn me() -> Who {
        Who {
            sid: sid(1),
            other: None,
            online: false,
            fingers: 0,
            way: Way::Itself,
        }
    }
    /// The same with a finger.
    fn mine() -> Who {
        Who { fingers: 1, ..me() }
    }
    /// Someone who is about to be added.
    fn chosen(n: u32) -> Who {
        listed(n, 0)
    }
    /// Someone who is listed with this many fingers.
    fn listed(n: u32, fingers: u8) -> Who {
        Who {
            sid: sid(n),
            other: (n != 1).then(|| account(n).map_or(UNKNOWN.into(), |one| one.shown())),
            online: n == 4,
            fingers,
            way: Way::People,
        }
    }
    /// The person who is signed in and has one finger, from the first page.
    fn from_first() -> Who {
        Who {
            way: Way::First,
            ..mine()
        }
    }
    fn why() -> Option<String> {
        Some(REASON.into())
    }

    #[test]
    fn a_new_user_is_led_from_the_finger_to_the_sign_in_screen() {
        let mut t = Test::new(facts(false, &[]), Tile::Off);
        assert_eq!(t.settle(), Page::Finger(me(), None));
        assert_eq!(t.press(Action::Enroll), Page::Password(mine(), None));
        // Whoever has none reads that one is needed.
        assert_eq!(t.save(""), Page::Password(mine(), why()));
        assert_eq!(t.save("secret"), Page::Try);
        // Nothing to look for before the screen was locked.
        t.app.tick();
        assert!(!t.app.looking);
        assert!(t.app.press(Action::Lock, None, 0));
        assert!(t.one());
        assert_eq!(t.calls(), "enroll:1.1 1=secret Trial lock");
        // Signed in with the password first, and by finger the second time.
        t.app.tick();
        assert!(t.one());
        assert_eq!(t.app.page, Page::Try);
        assert!(t.app.press(Action::Lock, None, 0));
        assert!(t.one());
        t.now().signed_in = Some("2026-01-02".into());
        t.app.tick();
        assert!(t.one());
        assert_eq!(t.app.page, Page::Keep);
        assert_eq!(t.press(Action::TurnOn), Page::On);
        assert_eq!(t.calls(), "enroll:1.1 1=secret Trial lock lock On");
        assert!(!t.app.press(Action::Close, None, 0));
        assert_eq!(t.now().tile, Tile::On);
    }
    #[test]
    fn each_start_goes_on_where_it_was() {
        let nobody: Done<Facts> = Err("no service".into());
        let damaged = Ok(Facts::decode("linked 1\ndamaged").unwrap());
        for (facts, tile, page) in [
            (facts(true, &["1p"]), Tile::On, Page::On),
            (facts(true, &["1p"]), Tile::Off, Page::Try),
            (facts(true, &["1p"]), Tile::Trial, Page::Try),
            (facts(false, &["1p"]), Tile::On, Page::Relink(None)),
            (facts(true, &["1"]), Tile::On, Page::Password(mine(), None)),
            (nobody, Tile::On, Page::Trouble("no service".into())),
            (damaged, Tile::On, Page::Trouble(DAMAGED.into())),
            // What others still need waits on their own page.
            (facts(true, &["2", "1p", "9pr"]), Tile::On, Page::On),
        ] {
            assert_eq!(Test::new(facts, tile).settle(), page);
        }
        let mut t = Test::new(facts(true, &["2p", "1pr"]), Tile::On);
        assert!(matches!(t.settle(), Page::Password(who, Some(_)) if who == mine()));
        assert_eq!(t.save("new"), Page::On);
        assert_eq!(t.calls(), "1=new");
    }
    #[test]
    fn turning_it_off_and_on_needs_no_new_try() {
        let mut t = Test::on(&["1p"]);
        t.now().signed_in = Some("2026-01-02".into());
        assert_eq!(t.press(Action::TurnOff), Page::Off);
        t.app.act(Action::Refresh, None, 0);
        assert_eq!(t.settle(), Page::Off);
        assert_eq!(t.press(Action::TurnOn), Page::On);
        assert_eq!(t.calls(), "Off On");
    }
    #[test]
    fn a_new_password_can_be_cancelled_and_a_wrong_one_changes_nothing() {
        let mut t = Test::on(&["1p", "2p"]);
        assert_eq!(t.press(Action::People), Page::People);
        for (row, n) in [(0, 1), (1, 2)] {
            let who = listed(n, 1);
            assert_eq!(t.press_at(Action::Open, row), Page::Person(who.clone()));
            let page = t.press(Action::NewPassword);
            assert_eq!(page, Page::Password(who.clone(), None));
            t.now().broken = Some(REASON);
            assert_eq!(t.save("wrong"), Page::Password(who.clone(), why()));
            t.now().broken = None;
            assert_eq!(t.labels(), ["Save", "Cancel"]);
            assert_eq!(t.press(Action::Person), Page::Person(who));
            assert_eq!(t.press(Action::People), Page::People);
        }
        t.press_at(Action::Open, 1);
        t.press(Action::NewPassword);
        assert_eq!(t.save("right"), Page::Person(listed(2, 1)));
        t.press(Action::People);
        assert_eq!(t.press(Action::Refresh), Page::On);
        assert_eq!(t.calls(), "1=wrong 2=wrong 2=right");
    }
    #[test]
    fn a_failure_shows_the_reason_and_can_be_repeated() {
        let mut t = Test::new(facts(false, &[]), Tile::Off);
        t.settle();
        t.now().broken = Some(REASON);
        assert!(t.app.press(Action::Enroll, None, 0));
        assert!(t.one());
        assert!(t.one());
        assert_eq!(t.app.page, Page::Saving(Stage::Touch, 40));
        assert_eq!(t.app.view().picture, Picture::Level(40));
        assert!(t.app.press(Action::Stop, None, 0));
        // Late progress does not hide that it is stopping.
        assert!(t.app.hear(News::Level(50)));
        assert_eq!(t.app.page, Page::Busy(STOPPING));
        assert!(t.app.view().text.contains("half a minute"));
        assert_eq!(t.settle(), Page::Finger(me(), why()));
        assert!(t.app.view().text.contains(REASON));
        // It was saved after all.
        t.now().broken = Some(LISTED);
        t.now().facts = facts(true, &["1"]);
        assert_eq!(t.press(Action::Enroll), Page::Password(mine(), None));
    }
    #[test]
    fn it_can_be_turned_off_while_something_is_missing() {
        let shown = |t: &Test| {
            let mut buttons = t.app.view().buttons.into_iter();
            buttons
                .find(|(_, a)| *a == Action::TurnOff)
                .map(|(label, _)| label)
        };
        const ALL: &str = "Turn off for all";
        for (facts, words) in [
            (facts(true, &[]), ALL),
            (facts(false, &["1p"]), "Turn off"),
            (facts(true, &["1"]), "Turn off"),
            (facts(true, &["1pr"]), "Turn off"),
            // It cannot tell who that would be.
            (Err("no service".into()), ALL),
        ] {
            for tile in [Tile::Off, Tile::Trial] {
                let mut t = Test::new(facts.clone(), tile);
                let page = t.settle();
                assert_eq!(shown(&t), None, "{page:?}");
            }
            let mut t = Test::new(facts, Tile::On);
            let page = t.settle();
            assert_eq!(shown(&t), Some(words), "{page:?}");
            assert_eq!(t.app.view().buttons.len(), 3);
            // It is off, and says so. After that comes what is missing.
            assert_eq!(t.press(Action::TurnOff), Page::TakenOff);
            assert_eq!(t.now().tile, Tile::Off);
            assert_eq!(shown(&t), None);
            assert_eq!(t.press(Action::Refresh), page);
            assert_eq!(shown(&t), None);
        }
        // While the T1 is in use there is only Cancel.
        let mut t = Test::new(facts(true, &[]), Tile::On);
        t.settle();
        t.now().broken = Some(REASON);
        assert!(t.app.press(Action::Enroll, None, 0));
        for stage in [
            Stage::Linking,
            Stage::Preparing,
            Stage::Known,
            Stage::Touch,
            Stage::Check,
        ] {
            assert!(t.app.hear(News::Stage(stage)));
            assert_eq!(t.app.view().buttons, [("Cancel", Action::Stop)]);
        }
        assert!(t.app.press(Action::Stop, None, 0));
        assert_eq!(t.settle(), Page::Finger(me(), why()));
        assert!(shown(&t).is_some());
        // Changing a password that works is not a problem to get away from.
        let mut t = Test::on(&["1p"]);
        t.press(Action::People);
        t.press(Action::Open);
        t.press(Action::NewPassword);
        assert_eq!(shown(&t), None);
        // Whoever turns it off for others knows that.
        let mut t = Test::new(facts(true, &["1", "2p"]), Tile::On);
        t.settle();
        assert_eq!(shown(&t), Some(ALL));
        let mut t = Test::on(&["1p", "2p"]);
        assert_eq!(shown(&t), Some(ALL));
        t.now().signed_in = Some("2026-01-02".into());
        assert_eq!(t.press(Action::TurnOff), Page::Off);
        assert_eq!(t.labels(), ["Turn on for all", "People", "Close"]);
    }
    #[test]
    fn a_warning_is_shown_before_it_goes_on() {
        let warned = |next| Page::Notice("simulated warning".into(), next);
        let mut t = Test::new(facts(false, &[]), Tile::Off);
        t.settle();
        t.now().warning = Some("simulated warning".into());
        assert_eq!(t.press(Action::Enroll), warned(None));
        assert!(t.app.view().text.contains("simulated warning"));
        assert_eq!(t.press(Action::GoOn), Page::Password(mine(), None));
        // It does not lose the person who was added.
        let mut t = Test::on(&["1p"]);
        t.now().warning = Some("simulated warning".into());
        t.press(Action::People);
        t.press(Action::Add);
        t.press(Action::Choose);
        assert_eq!(t.press(Action::Enroll), warned(Some(chosen(2))));
        assert_eq!(t.press(Action::GoOn), Page::Password(chosen(2), None));
        // After a second finger there is no password to type.
        let mut t = Test::on(&["1p"]);
        t.now().warning = Some("simulated warning".into());
        t.press(Action::AddFinger);
        assert_eq!(t.press(Action::Enroll), warned(Some(from_first())));
        assert_eq!(t.press(Action::GoOn), Page::Person(listed(1, 2)));
        // Closing the window meanwhile still closes it.
        let mut t = Test::new(facts(false, &[]), Tile::Off);
        t.settle();
        t.now().warning = Some("simulated warning".into());
        assert!(t.app.press(Action::Enroll, None, 0));
        assert!(t.app.press(Action::Close, None, 0));
        while t.one() {}
    }
    #[test]
    fn closing_waits_for_the_t1_and_ends_a_try() {
        let mut t = Test::new(facts(false, &[]), Tile::Off);
        t.settle();
        t.now().broken = Some(REASON);
        assert!(t.app.press(Action::Enroll, None, 0));
        assert!(t.app.press(Action::Close, None, 0), "closed too early");
        assert!(t.app.hurry());
        while t.one() {}
        assert!(!t.app.hurry());
        assert_eq!(t.calls(), "enroll:1.1");
        // A try that nobody finished leaves nothing on the lock screen.
        let mut t = Test::new(facts(true, &["1p"]), Tile::Off);
        t.settle();
        assert!(t.app.press(Action::Lock, None, 0));
        assert!(t.one());
        assert!(!t.app.press(Action::Close, None, 0));
        assert_eq!(t.now().tile, Tile::Off);
    }
    #[test]
    fn others_are_added_one_by_one_with_their_own_password() {
        let mut t = Test::on(&["1p"]);
        assert_eq!(t.labels(), ["Add a finger", "People", "Turn off", "Close"]);
        assert_eq!(t.press(Action::People), Page::People);
        assert_eq!(t.labels(), ["Open", "Add a person", "Back"]);
        assert_eq!(t.rows(), ["anna: 1 finger"]);
        // Whoever is listed cannot be added again.
        assert!(matches!(t.press(Action::Add), Page::Choose(_)));
        assert_eq!(
            t.rows(),
            [
                "Ben Example: ben",
                &format!("{LONG}: maximiliane.hohenst"),
                "Dora: dora, Microsoft account"
            ]
        );
        assert_eq!(t.press_at(Action::Choose, 1), Page::Finger(chosen(3), None));
        assert!(t.app.view().text.contains(LONG));
        assert_eq!(t.press(Action::Enroll), Page::Password(chosen(3), None));
        let text = t.app.view().text;
        assert!(text.contains(LONG) && text.contains("An administrator can"));
        // Not now. They are listed, and Touch ID stays on for the first one.
        assert_eq!(t.press(Action::People), Page::People);
        assert_eq!(
            t.rows(),
            [
                "anna: 1 finger",
                &format!("{LONG}: maximiliane.hohenst, 1 finger, no password yet")
            ]
        );
        assert_eq!(t.press(Action::Refresh), Page::On);
        t.press(Action::People);
        t.press_at(Action::Open, 1);
        assert_eq!(t.labels()[..2], ["Add password", "Add a finger"]);
        assert!(t.app.view().text.contains("password is still missing"));
        t.press(Action::NewPassword);
        // Only now they can sign in by finger, and read how.
        assert_eq!(t.save("third"), Page::Added(listed(3, 1)));
        assert!(t.app.view().text.contains(LONG));
        assert_eq!(t.press(Action::People), Page::People);
        // The next one, and then it is full.
        t.press(Action::Add);
        assert_eq!(t.press(Action::Choose), Page::Finger(chosen(2), None));
        t.press(Action::Enroll);
        assert_eq!(t.save("second"), Page::Added(chosen(2)));
        assert_eq!(t.press(Action::People), Page::People);
        assert_eq!(t.labels(), ["Open", "Back"]);
        assert_eq!(t.rows().len(), 3);
        // The sign-in screen was never touched for that.
        assert_eq!(t.calls(), "enroll:3.1 3=third enroll:2.1 2=second");
        assert_eq!(t.now().tile, Tile::On);
    }
    #[test]
    fn a_microsoft_account_comes_with_its_own_words() {
        let mut t = Test::on(&["1p", "2p", "4"]);
        t.press(Action::People);
        for (row, online) in [(1, false), (2, true)] {
            t.press_at(Action::Open, row);
            t.press(Action::NewPassword);
            let text = t.app.view().text;
            assert!(text.contains("not your PIN") && text.contains("An administrator can"));
            assert_eq!(text.contains("Microsoft account"), online);
            assert_eq!(text.contains("nowhere else"), !online);
            t.press(Action::Person);
            t.press(Action::People);
        }
        // Also for the person who is signed in.
        let mut found = look(t.desk.as_ref()).ok().unwrap();
        assert!(!found.online);
        (found.me, found.online) = (sid(4), true);
        let page = next(&found);
        assert!(matches!(&page, Page::Password(who, None) if who.online && who.other.is_none()));
        assert!(page.view(&[]).text.contains("Microsoft account"));
    }
    #[test]
    fn a_saving_for_someone_else_can_fail_or_stop() {
        let mut t = Test::on(&["1p"]);
        t.press(Action::People);
        t.press(Action::Add);
        t.press(Action::Choose);
        t.now().broken = Some(REASON);
        assert!(t.app.press(Action::Enroll, None, 0));
        assert!(t.app.press(Action::Stop, None, 0));
        assert_eq!(t.settle(), Page::Finger(chosen(2), why()));
        assert_eq!(t.labels(), ["Try again", "Cancel"]);
        assert_eq!(t.press(Action::People), Page::People);
        assert_eq!(t.rows(), ["anna: 1 finger"]);
    }
    #[test]
    fn a_second_finger_is_added_without_a_password() {
        let mut t = Test::on(&["1p", "2p"]);
        // For the person who is signed in. It says so, because nothing else would.
        t.press(Action::People);
        t.press(Action::Open);
        let page = t.press(Action::AddFinger);
        assert_eq!(page, Page::Finger(listed(1, 1), None));
        assert_eq!(t.press(Action::Person), Page::Person(listed(1, 1)));
        t.press(Action::People);
        t.press(Action::Refresh);
        // From the first page, and back to it.
        let first = Page::Finger(from_first(), None);
        assert_eq!(t.press(Action::AddFinger), first);
        let view = t.app.view();
        assert!(view.heading.contains("your second") && view.text.contains("your account"));
        assert_eq!(t.labels(), ["Start", "Cancel"]);
        assert_eq!(t.press(Action::Refresh), Page::On);
        assert_eq!(t.press(Action::AddFinger), first);
        // It does not work the first time, and the answer to the second try gets lost.
        t.now().broken = Some(REASON);
        assert!(t.app.press(Action::Enroll, None, 0));
        assert!(t.app.press(Action::Stop, None, 0));
        assert_eq!(t.settle(), Page::Finger(from_first(), why()));
        assert_eq!(t.labels(), ["Try again", "Cancel"]);
        t.now().broken = Some(LISTED);
        t.now().people()[0].fingers = 2;
        assert_eq!(t.press(Action::Enroll), Page::Person(listed(1, 2)));
        t.now().broken = None;
        let view = t.app.view();
        assert!(view.heading.starts_with("Two") && view.text.contains("the most for one"));
        assert_eq!(
            t.labels(),
            [
                "Change password",
                "Remove a finger",
                "Remove person",
                "Back"
            ]
        );
        t.press(Action::People);
        assert_eq!(t.rows(), ["anna: 2 fingers", "Ben Example: ben, 1 finger"]);
        assert_eq!(t.press(Action::Refresh), Page::On);
        assert_eq!(t.labels(), ["Close", "People", "Turn off for all"]);
        // And for somebody else.
        t.press(Action::People);
        assert_eq!(t.press_at(Action::Open, 1), Page::Person(listed(2, 1)));
        assert_eq!(
            t.labels(),
            ["Add a finger", "Change password", "Remove person", "Back"]
        );
        t.press(Action::AddFinger);
        let text = t.app.view().text;
        assert!(text.starts_with("Ben Example (ben):") && !text.contains("your"));
        assert_eq!(t.press(Action::Enroll), Page::Person(listed(2, 2)));
        assert_eq!(t.calls(), "enroll:1.2 enroll:1.2 enroll:2.2");
        assert_eq!(t.now().tile, Tile::On);
    }
    #[test]
    fn five_fingers_are_the_most() {
        let mut t = Test::on(&["1p", "2+p", "3+p"]);
        assert_eq!(t.labels(), ["Close", "People", "Turn off for all"]);
        t.press(Action::People);
        assert_eq!(t.labels(), ["Open", "Back"]);
        t.press(Action::Open);
        assert_eq!(t.labels(), ["Change password", "Remove person", "Back"]);
        assert!(t.app.view().text.contains("no room"));
        // Two people never fill it.
        let mut t = Test::on(&["1+p", "2+p"]);
        t.press(Action::People);
        assert_eq!(t.labels(), ["Open", "Add a person", "Back"]);
    }
    #[test]
    fn one_of_two_fingers_can_be_removed() {
        let mut t = Test::on(&["1+p", "2+"]);
        t.press(Action::People);
        t.press_at(Action::Open, 1);
        assert_eq!(t.press(Action::Fingers), Page::Fingers(listed(2, 2)));
        let ben = "Ben Example (ben)";
        assert_eq!(
            t.rows(),
            [
                format!("Finger 1: saved first, {ben}"),
                format!("Finger 2: saved last, {ben}")
            ]
        );
        // Enter and Escape remove nothing.
        assert_eq!(t.labels(), ["Cancel", "Remove"]);
        assert_eq!(t.press(Action::Person), Page::Person(listed(2, 2)));
        t.press(Action::Fingers);
        for nothing in [2, usize::MAX] {
            let page = t.press_at(Action::DeleteFinger, nothing);
            assert_eq!(page, Page::Fingers(listed(2, 2)));
        }
        t.now().broken = Some(REASON);
        let failed = t.press_at(Action::DeleteFinger, 1);
        assert_eq!(failed, Page::Stuck(listed(2, 2), REASON.into()));
        t.now().broken = None;
        assert_eq!(t.press(Action::Person), Page::Person(listed(2, 2)));
        t.press(Action::Fingers);
        let page = t.press_at(Action::DeleteFinger, 1);
        assert_eq!(page, Page::Person(listed(2, 1)));
        // There is no password either, and that comes first.
        assert_eq!(
            t.labels(),
            ["Add password", "Add a finger", "Remove person", "Back"]
        );
        t.press(Action::People);
        t.press(Action::Open);
        t.press(Action::Fingers);
        assert_eq!(t.rows(), ["Finger 1: saved first", "Finger 2: saved last"]);
        assert_eq!(t.press(Action::DeleteFinger), Page::Person(listed(1, 1)));
        assert_eq!(t.calls(), "remove:2.2 remove:2.2 remove:1.1");
    }
    #[test]
    fn a_person_reads_the_same_on_their_page_as_in_the_list() {
        // The third one has no password any more, and Windows refused the one before.
        let mut t = Test::on(&["1p", "2pr", "3r"]);
        t.press(Action::People);
        let list = t.rows();
        for (row, in_list, on_page, button) in [
            (1, "password refused", "Choose Change", "Change password"),
            (2, "no password yet", "still missing", "Add password"),
        ] {
            assert!(list[row].ends_with(in_list));
            t.press_at(Action::Open, row);
            assert!(t.app.view().text.contains(on_page));
            assert_eq!(t.labels()[0], button);
            t.press(Action::People);
        }
    }
    #[test]
    fn someone_who_is_gone_meanwhile_has_no_page() {
        let mut t = Test::on(&["1p", "2p"]);
        t.press(Action::People);
        t.press_at(Action::Open, 1);
        t.press(Action::NewPassword);
        t.now().people().truncate(1);
        assert_eq!(t.press(Action::Person), Page::People);
        // The person who is signed in lost the password. That comes first.
        t.press(Action::Open);
        t.press(Action::NewPassword);
        t.now().people()[0].password = false;
        assert_eq!(t.press(Action::Person), Page::Password(mine(), None));
    }
    #[test]
    fn nobody_is_sent_to_a_sign_in_screen_without_touch_id() {
        let mut t = Test::new(facts(true, &["1p"]), Tile::Off);
        assert_eq!(t.settle(), Page::Try);
        t.press(Action::People);
        t.press(Action::Add);
        t.press(Action::Choose);
        t.press(Action::Enroll);
        assert_eq!(t.save("second"), Page::People);
    }
    #[test]
    fn without_another_account_it_says_how_to_make_one() {
        let mut t = Test::on(&["1p", "2p"]);
        t.now().accounts.truncate(2);
        t.press(Action::People);
        assert_eq!(t.press(Action::Add), Page::Choose(Vec::new()));
        let view = t.app.view();
        assert!(view.text.contains("Other users") && view.text.contains("password"));
        assert!(view.list.is_empty());
        t.now().accounts.extend(account(4));
        t.press(Action::Add);
        assert_eq!(t.rows(), ["Dora: dora, Microsoft account"]);
        assert_eq!(t.press(Action::Choose), Page::Finger(chosen(4), None));
        assert_eq!(t.press(Action::Enroll), Page::Password(chosen(4), None));
        assert_eq!(t.press(Action::People), Page::People);
    }
    #[test]
    fn removing_asks_once_and_removes_only_the_chosen_person() {
        let mut t = Test::on(&["1p", "2+pr", "9p"]);
        t.press(Action::People);
        assert_eq!(
            t.rows(),
            [
                "anna: 1 finger",
                "Ben Example: ben, 2 fingers, password refused",
                "Unknown account: 1 finger, account gone"
            ]
        );
        let ben = Page::Person(listed(2, 2));
        assert_eq!(t.press_at(Action::Open, 1), ben);
        assert!(t.app.view().text.contains("no longer accepts"));
        assert_eq!(t.press(Action::Remove), Page::Remove(listed(2, 2)));
        let view = t.app.view();
        assert!(view.text.contains("Ben Example (ben)"));
        // Enter and Escape remove nobody.
        assert_eq!(view.buttons[0].1, Action::Person);
        assert_eq!(view.escape(), Some(Action::Person));
        assert_eq!(t.press(Action::Person), ben);
        assert_eq!(t.calls(), "");
        t.press(Action::Remove);
        t.now().broken = Some(REASON);
        let stuck = Page::Stuck(listed(2, 2), REASON.into());
        assert_eq!(t.press(Action::Delete), stuck);
        t.now().broken = None;
        assert_eq!(t.press(Action::Person), ben);
        assert_eq!(t.press(Action::People), Page::People);
        // An account that is gone has no password and gets no finger, but it can be removed.
        assert_eq!(t.press_at(Action::Open, 2), Page::Person(listed(9, 1)));
        assert_eq!(t.labels(), ["Remove person", "Back"]);
        assert_eq!(t.press(Action::Remove), Page::Remove(listed(9, 1)));
        assert_eq!(t.press(Action::Delete), Page::People);
        t.press_at(Action::Open, 1);
        assert_eq!(t.press(Action::Remove), Page::Remove(listed(2, 2)));
        assert_eq!(t.press(Action::Delete), Page::People);
        assert_eq!(t.calls(), "remove:2 remove:9 remove:2");
        // The last one stays.
        t.press(Action::Open);
        assert_eq!(t.press(Action::Remove), Page::Only(listed(1, 1)));
        assert_eq!(t.press(Action::Person), Page::Person(listed(1, 1)));
        assert_eq!(t.press(Action::People), Page::People);
        assert_eq!(t.calls(), "remove:2 remove:9 remove:2");
        assert_eq!(t.now().tile, Tile::On);
        // That page does not send anybody to a button that is not there.
        for (people, has, words) in [
            ("1p", true, "add it first"),
            ("1+p", true, "remove one of the two"),
            ("9+", false, "Add another person"),
        ] {
            let mut t = Test::on(&[people]);
            t.press(Action::People);
            t.press(Action::Open);
            let person = t.app.view();
            assert_eq!(person.text.contains("finger"), has, "{people}");
            assert_eq!(person.buttons.len(), if has { 4 } else { 2 });
            t.press(Action::Remove);
            let only = t.app.view();
            assert!(only.text.contains(words) && only.text.contains("Settings"));
            assert_eq!(only.text.contains("another finger"), has);
        }
    }
    #[test]
    fn whoever_has_no_finger_can_look_after_the_others() {
        let mut t = Test::on(&["1p", "2p"]);
        t.press(Action::People);
        t.press(Action::Open);
        assert_eq!(t.press(Action::Remove), Page::Remove(listed(1, 1)));
        assert!(t.app.view().heading.contains("yourself"));
        assert_eq!(t.press(Action::Delete), Page::People);
        assert_eq!(t.press(Action::Refresh), Page::On);
        assert!(t.app.view().text.starts_with("Everyone"));
        assert_eq!(t.labels(), ["Close", "People", "Turn off for all"]);
        // And can come back.
        t.press(Action::People);
        t.press(Action::Add);
        assert_eq!(t.press(Action::Choose), Page::Finger(chosen(1), None));
        assert_eq!(t.labels(), ["Start", "Cancel"]);
        assert_eq!(t.press(Action::Enroll), Page::Password(chosen(1), None));
        assert_eq!(t.save("again"), Page::Added(chosen(1)));
        assert_eq!(t.calls(), "remove:1 enroll:1.1 1=again");
        // Before the first sign-in by finger, someone has to try it.
        let mut t = Test::new(facts(true, &["2p"]), Tile::Off);
        assert_eq!(t.settle(), Page::Try);
        assert_eq!(t.press(Action::People), Page::People);
    }
    #[test]
    fn no_line_means_nobody() {
        let mut t = Test::on(&["1p", "2p"]);
        t.press(Action::People);
        for row in [2, usize::MAX] {
            assert_eq!(t.press_at(Action::Open, row), Page::People);
        }
        t.press(Action::Add);
        assert!(matches!(
            t.press_at(Action::Choose, usize::MAX),
            Page::Choose(_)
        ));
        // These belong to other pages.
        t.press(Action::People);
        for action in [
            Action::Enroll,
            Action::Save,
            Action::Delete,
            Action::GoOn,
            Action::Person,
            Action::AddFinger,
            Action::NewPassword,
            Action::Remove,
            Action::Fingers,
            Action::DeleteFinger,
        ] {
            assert!(t.app.press(action, typed("text"), 0));
            assert_eq!(t.app.page, Page::People);
        }
        assert_eq!(t.calls(), "");
    }

    /// Every page as it can look, also with long names and this reason.
    pub(crate) fn views(why: &str) -> Vec<View> {
        let mut views = Vec::new();
        for people in [
            &["1p"][..],
            &["2p", "3+r"],
            &["1pr", "3pr", "9+"],
            &["1+p", "3", "2+p"],
            &["9+"],
        ] {
            let t = Test::new(facts(true, people), Tile::On);
            let people = look(t.desk.as_ref()).unwrap().people;
            let (me, other) = (me(), listed(3, 1));
            let why = || Some(why.to_owned());
            let mut pages = vec![
                Page::Busy(STOPPING),
                Page::Busy("Checking with Windows"),
                Page::Trouble(why().unwrap()),
                Page::Notice(why().unwrap(), None),
                Page::Stuck(other.clone(), why().unwrap()),
                Page::Relink(None),
                Page::Relink(why()),
                Page::Try,
                Page::Keep,
                Page::On,
                Page::Off,
                Page::TakenOff,
                Page::Only(mine()),
                Page::Only(listed(1, 2)),
                Page::Only(listed(9, 2)),
                Page::Fingers(me.clone()),
                Page::Fingers(other.clone()),
                Page::Added(me.clone()),
                Page::Added(other.clone()),
                Page::People,
                Page::Choose(Vec::new()),
                Page::Choose((1..5).filter_map(account).collect()),
                Page::Remove(listed(1, 1)),
                Page::Remove(other.clone()),
            ];
            pages.extend(people.iter().map(|one| Page::Person(one.who.clone())));
            let online = Who {
                online: true,
                ..other.clone()
            };
            for who in [me, from_first(), chosen(3), other, online] {
                for why in [None, why()] {
                    pages.push(Page::Finger(who.clone(), why.clone()));
                    pages.push(Page::Password(who.clone(), why));
                }
            }
            pages.extend((0..10).map(|n| Page::Saving(Stage::from_number(n).unwrap(), 50)));
            views.extend(pages.into_iter().map(|page| page.view(&people)));
        }
        views
    }
    #[test]
    fn every_page_can_be_left_and_nobody_touches_too_early() {
        for view in views(REASON) {
            let heading = &view.heading;
            let away = |label: &str| ["Cancel", "Back", "Not now", "Close"].contains(&label);
            let ways = view.buttons.iter().filter(|(label, _)| away(label)).count();
            // Where there is a choice, there is one way out, and Escape takes it.
            assert_eq!(ways, usize::from(!view.buttons.is_empty()), "{heading}");
            assert_eq!(view.escape().is_some(), ways == 1);
            assert!(view.buttons.len() <= 4 && !heading.is_empty());
            // Escape never stores, removes or starts anything.
            let safe = [
                None,
                Some(Action::Close),
                Some(Action::People),
                Some(Action::Person),
                Some(Action::Refresh),
                Some(Action::Stop),
                Some(Action::TurnOff),
            ];
            assert!(safe.contains(&view.escape()));
            assert!(view.escape() != Some(Action::TurnOff) || heading == "It works");
        }
        let text = |stage| Page::Saving(stage, 0).view(&[]).text;
        assert!(text(Stage::Linking).contains("Do not touch"));
        assert!(text(Stage::Preparing).contains("Do not touch"));
        assert!(text(Stage::Removing).contains("Do not touch"));
        assert!(text(Stage::Touch).contains("do not press"));
        assert!(text(Stage::Saving).contains("off the sensor"));
    }
}

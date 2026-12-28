//! Messages between the administrator tool and the service.
use crate::{account::is_sid, host::Trigger};
use std::io::{Error, ErrorKind, Read, Result, Write};
use t1_windows::vault::Secret;

const MAGIC: [u8; 4] = *b"T1L1";
const HEADER: usize = 12;
/// Room for the log. Everything else is tiny.
const LIMIT: usize = 1024 * 1024;

pub const OK: u8 = 0;
pub const REFUSED: u8 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Status,
    Test(Trigger),
    Cancel,
    Results,
    /// Who has a finger and a password, and are the driver links there? See `Facts`.
    Facts,
    /// Start to save this `Finger`. How it goes is told by `Progress`.
    Enroll,
    /// This SID's password and fingers open nothing any more.
    Remove,
    /// See `Progress`. It also says that someone still waits for the finger.
    Progress,
    /// Store the Windows password of a listed person: `signin::bundle` of SID and password.
    SetPassword,
    /// Delete all stored passwords.
    ForgetPassword,
    /// This `Finger` opens nothing any more. The person has another one.
    RemoveFinger,
}
impl Command {
    const ALL: [Self; 14] = [
        Self::Status,
        Self::Test(Trigger::Now),
        Self::Test(Trigger::Boot),
        Self::Test(Trigger::Lock),
        Self::Test(Trigger::Resume),
        Self::Cancel,
        Self::Results,
        Self::Facts,
        Self::Enroll,
        Self::Remove,
        Self::Progress,
        Self::SetPassword,
        Self::ForgetPassword,
        Self::RemoveFinger,
    ];
    pub fn code(self) -> u8 {
        16 + Self::ALL
            .iter()
            .position(|c| *c == self)
            .expect("listed command") as u8
    }
    pub fn decode(code: u8) -> Option<Self> {
        Self::ALL.get(usize::from(code.checked_sub(16)?)).copied()
    }
}

pub struct Message {
    pub kind: u8,
    pub body: Secret,
}
impl Message {
    pub fn new(kind: u8, body: &[u8]) -> Self {
        Self {
            kind,
            body: Secret(body.to_vec()),
        }
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body.0).into_owned()
    }
    pub fn write(&self, io: &mut impl Write) -> Result<()> {
        if self.body.0.len() > LIMIT {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut head = [0u8; HEADER];
        head[..4].copy_from_slice(&MAGIC);
        head[4] = self.kind;
        head[8..].copy_from_slice(&(self.body.0.len() as u32).to_le_bytes());
        io.write_all(&head)?;
        io.write_all(&self.body.0)
    }
    pub fn read(io: &mut impl Read) -> Result<Self> {
        Self::read_up_to(io, LIMIT)
    }
    pub fn read_up_to(io: &mut impl Read, limit: usize) -> Result<Self> {
        let mut head = [0u8; HEADER];
        io.read_exact(&mut head)?;
        let size = u32::from_le_bytes([head[8], head[9], head[10], head[11]]) as usize;
        if head[..4] != MAGIC || head[5..8] != [0; 3] || size > limit {
            return Err(Error::new(ErrorKind::InvalidData, "unexpected message"));
        }
        let mut body = Secret(vec![0; size]);
        io.read_exact(&mut body.0)?;
        Ok(Self {
            kind: head[4],
            body,
        })
    }
}

/// One finger of a person: 1 is the one that was saved first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finger {
    pub who: String,
    pub number: u8,
}
impl Finger {
    pub fn encode(&self) -> String {
        format!("{} {}", self.who, self.number)
    }
    pub fn decode(text: &str) -> Option<Self> {
        let (who, number) = text.split_once(' ')?;
        let number = number.parse().ok().filter(|number| *number > 0)?;
        is_sid(who).then(|| Self {
            who: who.into(),
            number,
        })
    }
}
/// Someone with a saved finger.
#[derive(Clone, PartialEq, Eq)]
pub struct Person {
    pub sid: String,
    /// How many of their fingers are saved. Never 0.
    pub fingers: u8,
    /// Their Windows password is stored.
    pub password: bool,
    /// Windows refused it.
    pub refused: bool,
}
/// The service's answer to `Command::Facts`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// The T1 has its driver links.
    pub linked: bool,
    /// `None` if the saved fingers cannot be read.
    pub people: Option<Vec<Person>>,
}
impl Facts {
    pub fn encode(&self) -> String {
        let mut lines = vec![format!("linked {}", u8::from(self.linked))];
        let Some(people) = &self.people else {
            lines.push("damaged".into());
            return lines.join("\n");
        };
        lines.extend(people.iter().map(|one| {
            let password = if one.password { "p" } else { "" };
            let refused = if one.refused { "r" } else { "" };
            format!("person {} {} {password}{refused}", one.sid, one.fingers)
        }));
        lines.join("\n")
    }
    pub fn decode(text: &str) -> Option<Self> {
        let mut lines = text.split('\n');
        let linked = match lines.next()? {
            "linked 1" => true,
            "linked 0" => false,
            _ => return None,
        };
        let mut people = Some(Vec::new());
        for line in lines {
            if line == "damaged" {
                people = None;
                continue;
            }
            let (finger, flags) = line.strip_prefix("person ")?.rsplit_once(' ')?;
            let last = Finger::decode(finger)?;
            people.as_mut()?.push(Person {
                sid: last.who,
                fingers: last.number,
                password: flags.contains('p'),
                refused: flags.contains('r'),
            });
        }
        Some(Self { linked, people })
    }
}
/// The service's answer to `Command::Progress`: how the saving of a finger goes, or how it ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    Nothing,
    /// The number of an `enroll::Stage`, and how much of the finger is there, in percent.
    Working(u8, u8),
    Done(String),
    Failed(String),
}
impl Progress {
    pub fn encode(&self) -> String {
        match self {
            Self::Nothing => "nothing".into(),
            Self::Working(stage, percent) => format!("working {stage} {percent}"),
            Self::Done(words) => format!("done {words}"),
            Self::Failed(words) => format!("failed {words}"),
        }
    }
    pub fn decode(text: &str) -> Option<Self> {
        let (kind, rest) = text.split_once(' ').unwrap_or((text, ""));
        match kind {
            "nothing" => Some(Self::Nothing),
            "working" => {
                let (stage, percent) = rest.split_once(' ')?;
                Some(Self::Working(stage.parse().ok()?, percent.parse().ok()?))
            }
            "done" => Some(Self::Done(rest.into())),
            "failed" => Some(Self::Failed(rest.into())),
            _ => None,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn messages_and_commands_survive_a_round_trip() {
        for c in Command::ALL {
            assert_eq!(Command::decode(c.code()), Some(c));
            let mut raw = Vec::new();
            Message::new(c.code(), b"body").write(&mut raw).unwrap();
            let back = Message::read(&mut raw.as_slice()).unwrap();
            assert_eq!((back.kind, back.text()), (c.code(), "body".into()));
        }
        for code in [OK, REFUSED, 15, 30, 255] {
            assert_eq!(Command::decode(code), None);
        }
    }
    #[test]
    fn malformed_messages_are_refused_without_allocating() {
        let mut raw = Vec::new();
        Message::new(16, b"x").write(&mut raw).unwrap();
        for (at, value) in [(0, b'X'), (5, 1), (11, 0xff)] {
            let mut bad = raw.clone();
            bad[at] = value;
            assert!(Message::read(&mut bad.as_slice()).is_err());
        }
        assert!(Message::read(&mut &raw[..raw.len() - 1]).is_err());
        assert!(Message::read_up_to(&mut raw.as_slice(), 0).is_err());
        assert!(Message::read_up_to(&mut raw.as_slice(), 1).is_ok());
    }
    #[test]
    fn facts_and_progress_survive_a_round_trip() {
        let person = |sid: &str, fingers, password, refused| Person {
            sid: sid.into(),
            fingers,
            password,
            refused,
        };
        for people in [
            None,
            Some(vec![]),
            Some(vec![person("S-1-5-21-1", 1, false, false)]),
            Some(vec![
                person("S-1-5-21-1", 2, true, true),
                person("S-1-5-21-2", 1, true, false),
                person("S-1-5-21-3", 2, false, true),
            ]),
        ] {
            for linked in [false, true] {
                let people = people.clone();
                let facts = Facts { linked, people };
                assert!(Facts::decode(&facts.encode()) == Some(facts));
            }
        }
        for bad in [
            "",
            "linked",
            "linked 2",
            "linked 1\nperson x 1 p",
            "linked 1\nperson S-1-5-21-1 p",
            "linked 1\nperson S-1-5-21-1 0 p",
            "damaged",
        ] {
            assert!(Facts::decode(bad).is_none(), "{bad}");
        }
        assert!(Facts::decode("linked 1\ndamaged\nperson S-1-5-21-1 1 p").is_none());
        let finger = Finger {
            who: "S-1-5-21-1".into(),
            number: 2,
        };
        assert_eq!(Finger::decode(&finger.encode()), Some(finger));
        for bad in [
            "",
            "S-1-5-21-1",
            "S-1-5-21-1 ",
            "S-1-5-21-1 0",
            "x 1",
            "S-1-5-21-1 1 2",
        ] {
            assert_eq!(Finger::decode(bad), None, "{bad}");
        }
        for state in [
            Progress::Nothing,
            Progress::Working(3, 100),
            Progress::Done("Saved. Good.".into()),
            Progress::Failed("Not saved: try again.".into()),
        ] {
            assert_eq!(Progress::decode(&state.encode()), Some(state));
        }
        for bad in ["", "working", "working 3", "working 3 x", "working 300 1"] {
            assert_eq!(Progress::decode(bad), None);
        }
    }
}

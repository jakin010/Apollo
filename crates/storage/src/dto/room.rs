use serde::{Deserialize, Serialize};

/// The free slots of a machine when it last said so. A hint: they may be gone
/// by now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Room {
    pub normal: u32,
    pub bulk: u32,
    pub scoring: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_room_reads_back_from_its_json_and_a_missing_kind_of_slot_is_none() {
        let room = Room {
            normal: 1,
            bulk: 2,
            scoring: 3,
        };
        let json = serde_json::to_string(&room).unwrap();
        assert_eq!(json, r#"{"normal":1,"bulk":2,"scoring":3}"#);
        assert_eq!(serde_json::from_str::<Room>(&json).unwrap(), room);
        let other: Room = serde_json::from_str(r#"{"bulk":2,"later":9}"#).unwrap();
        assert_eq!(
            other,
            Room {
                bulk: 2,
                ..Room::default()
            }
        );
    }
}

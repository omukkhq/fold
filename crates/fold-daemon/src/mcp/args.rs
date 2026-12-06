use serde::de::Error as _;
use serde::{Deserialize, Deserializer};

/// A version argument as agents send it: the number 2, or the text "2" or "v2" that they copy from a result, which prints versions as `v2`.
#[derive(Deserialize)]
#[serde(untagged)]
enum VersionArg {
    Number(u32),
    Text(String),
}

impl VersionArg {
    fn number<E: serde::de::Error>(self) -> Result<u32, E> {
        match self {
            VersionArg::Number(number) => Ok(number),
            VersionArg::Text(text) => {
                let digits = text.strip_prefix('v').unwrap_or(&text);
                if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(E::custom("a version is a number such as 2"));
                }
                digits
                    .parse()
                    .map_err(|_| E::custom("a version is a number such as 2"))
            }
        }
    }
}

/// A required version argument: 2, "2" or "v2" give 2.
pub(crate) fn version<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    VersionArg::deserialize(deserializer)?.number()
}

/// An optional version argument: absent or null is `None`, else as [`version`].
pub(crate) fn optional_version<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u32>, D::Error> {
    Option::<VersionArg>::deserialize(deserializer)?
        .map(VersionArg::number)
        .transpose()
}

/// A list of ids that also takes one id given alone, such as `"m-3"` for `["m-3"]`.
pub(crate) fn one_or_many<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    match OneOrMany::deserialize(deserializer) {
        Ok(OneOrMany::One(id)) => Ok(vec![id]),
        Ok(OneOrMany::Many(ids)) => Ok(ids),
        Err(_) => Err(D::Error::custom(
            "give an id such as \"m-3\" or a list of ids",
        )),
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::json;

    #[derive(Debug, Deserialize)]
    struct Input {
        #[serde(deserialize_with = "super::version")]
        version: u32,
        #[serde(default, deserialize_with = "super::optional_version")]
        since: Option<u32>,
        #[serde(default, deserialize_with = "super::one_or_many")]
        ids: Vec<String>,
    }

    fn read(value: serde_json::Value) -> Result<Input, serde_json::Error> {
        serde_json::from_value(value)
    }

    #[test]
    fn a_version_is_a_number_a_numeric_text_or_v_and_digits() {
        for given in [json!(2), json!("2"), json!("v2")] {
            assert_eq!(read(json!({ "version": given })).unwrap().version, 2);
        }
        let input = read(json!({ "version": 1, "since": "v1" })).unwrap();
        assert_eq!(input.since, Some(1));
        let input = read(json!({ "version": 1, "since": null })).unwrap();
        assert_eq!(input.since, None);
        assert_eq!(read(json!({ "version": 1 })).unwrap().since, None);
    }

    #[test]
    fn any_other_version_text_is_refused() {
        for given in [
            json!("V2"),
            json!("v"),
            json!(""),
            json!("2.0"),
            json!("-1"),
            json!(" 2"),
            json!("vv2"),
            json!("version 2"),
            json!("v99999999999"),
            json!(-1),
            json!(2.5),
            json!(true),
        ] {
            assert!(read(json!({ "version": given })).is_err(), "{given}");
            assert!(
                read(json!({ "version": 1, "since": given })).is_err(),
                "{given}"
            );
        }
    }

    #[test]
    fn ids_take_one_id_or_a_list() {
        let one = read(json!({ "version": 1, "ids": "m-3" })).unwrap();
        assert_eq!(one.ids, ["m-3"]);
        let many = read(json!({ "version": 1, "ids": ["m-3", "m-4"] })).unwrap();
        assert_eq!(many.ids, ["m-3", "m-4"]);
        assert!(read(json!({ "version": 1, "ids": 3 })).is_err());
    }
}

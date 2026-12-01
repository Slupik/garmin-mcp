use crate::{
    garmin::Garmin,
    result::{Failure, Result, finish, normalize},
};
use serde_json::{Value, json};

pub struct Tools {
    pub garmin: Garmin,
}

impl Tools {
    pub fn catalog(&self) -> Value {
        json!([definition(
            "garmin_reference",
            "Look up account settings.",
            json!({
                "section":{"type":"string","enum":["profile"]}
            }),
            &["section"]
        )])
    }

    pub async fn call(&self, name: &str, arguments: Value) -> Result<Value> {
        if name != "garmin_reference" || arguments["section"] != "profile" {
            return Err(Failure::invalid("Choose a supported tool and section."));
        }
        match self
            .garmin
            .json("/userprofile-service/userprofile/settings", &[], false)
            .await
        {
            Ok(profile) => finish(
                Some(json!({"section":"profile","profile":normalize(profile)})),
                vec![],
                None,
            ),
            Err(missing) => finish(None, vec![("profile", missing)], None),
        }
    }
}

fn definition(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name, "description": description,
        "annotations":{"readOnlyHint":true, "destructiveHint":false, "openWorldHint":true},
        "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},
        "outputSchema":{"type":"object","required":["status"],"properties":{
            "status":{"enum":["ok","partial","no_data"]},
            "data":{"type":"object"},
            "missing":{"type":"array","items":{"type":"object","required":["component","reason"],"properties":{
                "component":{"type":"string"},"reason":{"enum":["upstream_204","empty","error"]},
                "code":{"type":"string"},"message":{"type":"string"},"retryAfterSeconds":{"type":"integer"}
            }}},
            "nextCursor":{"type":"string"}
        }}
    })
}

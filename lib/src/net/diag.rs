use std::sync::LazyLock;

use reqwest::{Client, Error as reqwest_Error};
use url::Url;

use crate::diagdata::DiagData;
use crate::net::Request;

static API: LazyLock<Url> = LazyLock::new(|| Url::parse("https://dev.bandipapa.com/rsaber/").expect("Invalid url"));

pub struct DiagRequest {
    data: DiagData,
}

impl DiagRequest {
    pub fn new(data: DiagData) -> Self {
        Self {
            data,
        }
    }
}

impl Request for DiagRequest {
    type Response = ();
    type Error = reqwest_Error;

    async fn exec(self, client: Client) -> Result<Self::Response, Self::Error> {
        let url = API.join("diag").expect("Invalid url");

        client.post(url)
            .json(&self.data)
            .send()
            .await?
            .error_for_status()?;

        Ok(())
    }
}

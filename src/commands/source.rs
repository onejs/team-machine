//! explicit source reads use the workspace file authority, never shell output.

use std::io::{self, Write};

use anyhow::Result;

use crate::cli::SourceArgs;
use crate::commands::federated::DaemonClient;

pub fn run(request: SourceArgs) -> Result<i32> {
    let client = DaemonClient::load()?;
    let bytes = client.get_bytes(&request_path(&request))?;
    let mut output = io::stdout().lock();
    output.write_all(&bytes)?;
    output.flush()?;
    Ok(0)
}

pub(crate) fn request_path(request: &SourceArgs) -> String {
    let mut url = reqwest::Url::parse("http://localhost/api/share/view/").expect("static url");
    {
        let mut segments = url.path_segments_mut().expect("base url");
        segments.pop_if_empty();
        segments.extend(request.path.split('/'));
    }
    url.query_pairs_mut()
        .append_pair("project_id", &request.project)
        .append_pair("content", "source");
    format!("{}?{}", url.path(), url.query().expect("source query"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_request_encodes_path_without_query_injection() {
        let request = SourceArgs {
            project: "project-1".into(),
            path: "src/a ?content=mixed.ts".into(),
        };
        let path = request_path(&request);
        let parsed = reqwest::Url::parse(&format!("http://localhost{path}")).unwrap();
        assert_eq!(parsed.path(), "/api/share/view/src/a%20%3Fcontent=mixed.ts");
        assert_eq!(
            parsed.query_pairs().collect::<Vec<_>>(),
            vec![
                ("project_id".into(), "project-1".into()),
                ("content".into(), "source".into())
            ]
        );
    }
}

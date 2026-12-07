use anyhow::{Result, bail};

use crate::session::{self, PendingQuestion, SessionRecord};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerSelection {
    Text(String),
    OptionIndex(usize),
    OptionLabel(String),
}

pub fn resolve_for_session(session_id: &str, selection: &AnswerSelection) -> Result<String> {
    match selection {
        AnswerSelection::Text(_) => resolve(selection, None),
        AnswerSelection::OptionIndex(_) | AnswerSelection::OptionLabel(_) => {
            let mut record = session::load_record(session_id)?;
            session::enrich_pending_question_from_events(&mut record);
            resolve_for_record(&record, selection)
        }
    }
}

pub fn resolve_for_record(record: &SessionRecord, selection: &AnswerSelection) -> Result<String> {
    let pending = record.pending_question.as_ref();
    let label = resolve(selection, pending)?;
    if let AnswerSelection::OptionIndex(index) = selection
        && pending.is_some_and(|question| question.approval)
        && session::uses_acp_input(record)
    {
        return Ok((index + 1).to_string());
    }
    Ok(label)
}

pub fn resolve(selection: &AnswerSelection, pending: Option<&PendingQuestion>) -> Result<String> {
    match selection {
        AnswerSelection::Text(text) => {
            if text.is_empty() {
                bail!("answer text must not be empty");
            }
            Ok(text.clone())
        }
        AnswerSelection::OptionIndex(index) => {
            let options = pending_options(pending)?;
            let Some(option) = options.get(*index) else {
                bail!(
                    "answer option_index {index} out of range for {} option(s)",
                    options.len()
                );
            };
            if option.label.is_empty() {
                bail!("answer option_index {index} has an empty label");
            }
            Ok(option.label.clone())
        }
        AnswerSelection::OptionLabel(label) => {
            if label.is_empty() {
                bail!("answer option_label must not be empty");
            }
            let options = pending_options(pending)?;
            let mut matches = options.iter().filter(|option| option.label == *label);
            let Some(option) = matches.next() else {
                bail!("answer option_label `{label}` is not in the pending question options");
            };
            if matches.next().is_some() {
                bail!("answer option_label `{label}` matches multiple pending question options");
            }
            Ok(option.label.clone())
        }
    }
}

fn pending_options(
    pending: Option<&PendingQuestion>,
) -> Result<&[crate::activity::QuestionOption]> {
    let Some(question) = pending else {
        bail!("session has no pending question with selectable options");
    };
    let Some(options) = question
        .options
        .as_deref()
        .filter(|options| !options.is_empty())
    else {
        bail!("pending question has no selectable options");
    };
    Ok(options)
}

//! Clarify tool: ask user questions with choices

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Value};

use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};

use std::sync::Arc;

use crate::registry::ToolRegistry;

// ---------------------------------------------------------------------------
// ClarifyBackend trait
// ---------------------------------------------------------------------------

/// One question of a clarify call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub question: String,
    /// Choice labels as the user sees them.
    pub choices: Vec<String>,
    /// The user may pick several choices.
    pub multi_select: bool,
}

/// Backend for presenting clarification questions to the user.
#[async_trait]
pub trait ClarifyBackend: Send + Sync {
    /// Ask the user a question and return their answer.
    async fn ask(&self, question: &str, choices: Option<&[String]>) -> Result<String, ToolError>;

    /// Ask every question of one call. A backend with a form overrides this;
    /// the default asks one by one with [`ClarifyBackend::ask`].
    async fn ask_all(&self, questions: &[Question]) -> Result<String, ToolError> {
        let mut replies = Vec::with_capacity(questions.len());
        for question in questions {
            let choices = (!question.choices.is_empty()).then_some(question.choices.as_slice());
            replies.push(self.ask(&question.question, choices).await?);
        }
        Ok(if replies.len() == 1 {
            replies.remove(0)
        } else {
            let replies: Vec<Value> = replies
                .into_iter()
                .map(|reply| serde_json::from_str(&reply).unwrap_or(Value::String(reply)))
                .collect();
            json!({ "responses": replies }).to_string()
        })
    }
}

/// The tool result in the reference shape: one response per question (`None`: the user
/// did not answer it) and how the wait ended.
pub fn clarify_reply(questions: &[Question], answers: &[Option<Vec<String>>]) -> String {
    let mut outcome = "answered";
    let responses: Vec<_> = questions
        .iter()
        .enumerate()
        .map(|(index, question)| {
            let answer = answers.get(index).and_then(Option::as_ref);
            if answer.is_none() {
                outcome = "cancelled";
            }
            json!({
                "question": question.question,
                "choices_offered": (!question.choices.is_empty()).then_some(&question.choices),
                "status": if answer.is_some() { "answered" } else { "unanswered" },
                "user_response": match answer {
                    Some(values) if question.multi_select => json!(values),
                    Some(values) => json!(values.first()),
                    None => Value::Null,
                },
            })
        })
        .collect();
    json!({ "responses": responses, "outcome": outcome }).to_string()
}

/// Make `backend` the one that asks the user, in a registry that has the `clarify` tool.
pub fn register_clarify(registry: &ToolRegistry, backend: Arc<dyn ClarifyBackend>) {
    if !registry.deregister("clarify") {
        return;
    }
    let handler = Arc::new(ClarifyHandler::new(backend));
    let schema = handler.schema();
    let description = schema.description.clone();
    registry.register(
        "clarify",
        "clarify",
        schema,
        handler,
        Arc::new(|| true),
        vec![],
        true,
        description,
        "❓",
        None,
    );
}

// ---------------------------------------------------------------------------
// ClarifyHandler
// ---------------------------------------------------------------------------

/// Tool for asking the user clarification questions.
pub struct ClarifyHandler {
    backend: Arc<dyn ClarifyBackend>,
}

impl ClarifyHandler {
    pub fn new(backend: Arc<dyn ClarifyBackend>) -> Self {
        Self { backend }
    }
}

/// Questions one call may carry.
const MAX_QUESTIONS: usize = 5;
/// Choices every question carries; the user can also type an own answer.
const CHOICES: usize = 3;
/// Mark of the first choice; it never reaches the answer.
const RECOMMENDED: &str = "(Рекомендуется)";
const SHAPE: &str = "Pass questions=[{question, choices, multi_select?}] with 1 to 5 entries and \
                     exactly 3 non-empty choices in each, the recommended one first. Send the call again.";

/// The questions of one call. A flat `question` + `choices` call is a one-entry list.
fn parse_questions(params: &Value) -> Result<Vec<Question>, ToolError> {
    match params.get("questions") {
        None => Ok(vec![parse_question(params)?]),
        Some(Value::Array(list)) if (1..=MAX_QUESTIONS).contains(&list.len()) => {
            list.iter().map(parse_question).collect()
        }
        Some(_) => Err(ToolError::InvalidParams(SHAPE.into())),
    }
}

fn parse_question(entry: &Value) -> Result<Question, ToolError> {
    let text = |value: &Value| value.as_str().map(str::trim).unwrap_or_default().to_owned();
    let question = entry.get("question").map(text).unwrap_or_default();
    let choices: Vec<String> = entry
        .get("choices")
        .and_then(Value::as_array)
        .map(|list| list.iter().map(text).filter(|c| !c.is_empty()).collect())
        .unwrap_or_default();
    if question.is_empty() || choices.len() != CHOICES {
        return Err(ToolError::InvalidParams(SHAPE.into()));
    }
    // The first choice is the recommended one; the form shows that.
    let mut choices = choices;
    let first = choices[0].trim_end_matches(RECOMMENDED).trim_end();
    choices[0] = format!("{first} {RECOMMENDED}");
    Ok(Question {
        question,
        choices,
        multi_select: entry.get("multi_select").and_then(Value::as_bool) == Some(true),
    })
}

#[async_trait]
impl ToolHandler for ClarifyHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let reply = self.backend.ask_all(&parse_questions(&params)?).await?;
        Ok(reply.replace(&format!(" {RECOMMENDED}"), ""))
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "questions".into(),
            json!({
                "type": "array",
                "minItems": 1,
                "maxItems": MAX_QUESTIONS,
                "description": "The questions, asked together in one form",
                "items": {
                    "type": "object",
                    "properties": {
                        "question": {
                            "type": "string",
                            "description": "The question to ask the user"
                        },
                        "choices": {
                            "type": "array",
                            "minItems": CHOICES,
                            "maxItems": CHOICES,
                            "items": { "type": "string" },
                            "description": "Exactly 3 choices, the recommended one first. The form adds the own-answer row itself."
                        },
                        "multi_select": {
                            "type": "boolean",
                            "description": "The user may pick several choices"
                        }
                    },
                    "required": ["question", "choices"]
                }
            }),
        );

        tool_schema(
            "clarify",
            "Ask the user up to 5 clarification questions at once. Each has exactly 3 choices and the \
             user can also type an own answer. A closed form returns outcome=cancelled.",
            JsonSchema::object(props, vec!["questions".into()]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockClarifyBackend;
    #[async_trait]
    impl ClarifyBackend for MockClarifyBackend {
        async fn ask(
            &self,
            question: &str,
            _choices: Option<&[String]>,
        ) -> Result<String, ToolError> {
            Ok(format!("User answered: (question was: {})", question))
        }
    }

    #[tokio::test]
    async fn test_clarify_schema() {
        let handler = ClarifyHandler::new(Arc::new(MockClarifyBackend));
        assert_eq!(handler.schema().name, "clarify");
    }

    #[tokio::test]
    async fn test_clarify_execute() {
        let handler = ClarifyHandler::new(Arc::new(MockClarifyBackend));
        let result = handler
            .execute(json!({"question": "Which option?", "choices": ["A", "B", "C"]}))
            .await
            .unwrap();
        assert!(result.contains("Which option?"));
    }

    /// Records the choices of the form and picks the first one.
    #[derive(Default)]
    struct FirstChoice(std::sync::Mutex<Vec<String>>);

    #[async_trait]
    impl ClarifyBackend for FirstChoice {
        async fn ask(&self, _: &str, choices: Option<&[String]>) -> Result<String, ToolError> {
            let choices = choices.unwrap_or_default();
            *self.0.lock().unwrap() = choices.to_vec();
            Ok(choices[0].clone())
        }
    }

    #[tokio::test]
    async fn the_first_choice_is_marked_and_the_answer_is_not() {
        let backend = Arc::new(FirstChoice::default());
        let handler = ClarifyHandler::new(backend.clone());
        for first in ["A", "A (Рекомендуется)"] {
            let answer = handler
                .execute(json!({"question": "Which?", "choices": [first, "B", "C"]}))
                .await
                .unwrap();
            assert_eq!(*backend.0.lock().unwrap(), ["A (Рекомендуется)", "B", "C"]);
            assert_eq!(answer, "A");
        }
    }

    #[tokio::test]
    async fn any_other_number_of_choices_is_sent_back() {
        let handler = ClarifyHandler::new(Arc::new(MockClarifyBackend));
        for choices in [0, 1, 2, 4, 5] {
            let choices = vec!["A"; choices];
            let call = json!({"question": "Which?", "choices": choices});
            let out = handler.execute(call).await;
            assert!(
                matches!(out, Err(ToolError::InvalidParams(_))),
                "{choices:?}"
            );
        }
        let blank = json!({"question": "Which?", "choices": ["A", "B", " "]});
        assert!(handler.execute(blank).await.is_err());
    }

    #[tokio::test]
    async fn several_questions_in_one_call_are_answered_in_order() {
        let handler = ClarifyHandler::new(Arc::new(MockClarifyBackend));
        let choices = ["A", "B", "C"];
        let result = handler
            .execute(json!({"questions": [
                {"question": "First?", "choices": choices},
                {"question": "Second?", "choices": choices, "multi_select": true},
            ]}))
            .await
            .unwrap();
        let (first, second) = (result.find("First?"), result.find("Second?"));
        assert!(first.is_some() && first < second, "{result}");
        let six = vec![json!({"question": "?", "choices": choices}); 6];
        assert!(handler.execute(json!({"questions": six})).await.is_err());
        assert!(handler.execute(json!({"questions": []})).await.is_err());
    }
}

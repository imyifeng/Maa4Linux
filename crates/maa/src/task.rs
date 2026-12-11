//! Strongly typed task parameters for the two tasks `maa4linux run` exposes.
//!
//! MaaCore accepts one JSON object per `AsstAppendTask`; this module owns the
//! field names so a typo cannot silently reach the core. The CLI spec grammar
//! is deliberately tiny:
//!
//! ```text
//! StartUp
//! StartUp{client_type="Official",account_name="doctor"}
//! Fight{stage="1-7",times=6,medicine=1,series=6}
//! ```
//!
//! Values are strings in double (or single) quotes, integers, or `true` /
//! `false`. Invalid combinations are rejected here, before any core call.

use std::collections::HashSet;
use std::fmt;

use serde_json::{Map, Value, json};

/// Client types MaaCore's `client_type` accepts, in display order.
pub const CLIENT_TYPES: [&str; 6] = [
    "Official", "Bilibili", "txwy", "YoStarEN", "YoStarJP", "YoStarKR",
];

/// Default order in which an `Infrast` task visits facilities.
pub const DEFAULT_FACILITY_ORDER: [&str; 11] = [
    "Power",
    "Office",
    "Control",
    "Mfg",
    "Trade",
    "Reception",
    "Recycle",
    "Dorm",
    "Processing",
    "Training",
    "AssistantChange",
];

/// Task types the one-key queue can hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TaskType {
    StartUp,
    Fight,
    Infrast,
    Recruit,
    Mall,
    Award,
}

impl TaskType {
    /// Every task card, in menu order.
    pub const ALL: [TaskType; 6] = [
        TaskType::StartUp,
        TaskType::Fight,
        TaskType::Infrast,
        TaskType::Recruit,
        TaskType::Mall,
        TaskType::Award,
    ];

    /// Order a fresh config starts with: launch, fight, base, recruit, shop,
    /// awards.
    pub const DEFAULT_QUEUE: [TaskType; 6] = Self::ALL;

    /// Exact string MaaCore expects in `AsstAppendTask`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StartUp => "StartUp",
            Self::Fight => "Fight",
            Self::Infrast => "Infrast",
            Self::Recruit => "Recruit",
            Self::Mall => "Mall",
            Self::Award => "Award",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "StartUp" => Some(Self::StartUp),
            "Fight" => Some(Self::Fight),
            "Infrast" => Some(Self::Infrast),
            "Recruit" => Some(Self::Recruit),
            "Mall" => Some(Self::Mall),
            "Award" => Some(Self::Award),
            _ => None,
        }
    }
}

impl fmt::Display for TaskType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `StartUp` parameters.
///
/// `client_type` defaults to the official client and `start_game_enabled` to
/// `true`: `run --task StartUp` should launch the game, not only wait for a
/// main screen that is already there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartUpParams {
    pub client_type: String,
    pub account_name: Option<String>,
    pub start_game_enabled: bool,
}

impl Default for StartUpParams {
    fn default() -> Self {
        Self {
            client_type: "Official".to_owned(),
            account_name: None,
            start_game_enabled: true,
        }
    }
}

/// `Fight` parameters.
///
/// `series` is the in-game auto-battle count ("代理指挥" / 连战): `-1` keeps
/// the current setting, `0` picks the maximum available, `1..=10` is
/// explicit. It is omitted when the user does not set it, so MaaCore's
/// default (1) applies.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FightParams {
    pub stage: String,
    pub times: Option<i32>,
    pub medicine: i32,
    pub stone: i32,
    pub series: Option<i32>,
    pub client_type: Option<String>,
}

impl FightParams {
    /// A fight that runs `times` times on `stage`.
    pub fn new(stage: impl Into<String>, times: i32) -> Self {
        Self {
            stage: stage.into(),
            times: Some(times),
            ..Self::default()
        }
    }

    /// The one-key queue default: current stage, unlimited, auto series.
    pub fn default_for_queue() -> Self {
        Self {
            series: Some(0),
            ..Self::default()
        }
    }

    fn from_json(value: &Value) -> Self {
        let mut params = Self::default();
        let Some(object) = value.as_object() else {
            return params;
        };
        if let Some(stage) = object.get("stage").and_then(Value::as_str) {
            params.stage = stage.to_owned();
        }
        if let Some(times) = object
            .get("times")
            .and_then(Value::as_i64)
            .and_then(|value| i32::try_from(value).ok())
            .filter(|value| *value > 0)
        {
            params.times = Some(times);
        }
        if let Some(medicine) = object
            .get("medicine")
            .and_then(Value::as_i64)
            .and_then(|value| i32::try_from(value).ok())
            .filter(|value| *value >= 0)
        {
            params.medicine = medicine;
        }
        if let Some(stone) = object
            .get("stone")
            .and_then(Value::as_i64)
            .and_then(|value| i32::try_from(value).ok())
            .filter(|value| *value >= 0)
        {
            params.stone = stone;
        }
        if let Some(series) = object
            .get("series")
            .and_then(Value::as_i64)
            .and_then(|value| i32::try_from(value).ok())
            .filter(|value| (-1..=10).contains(value))
        {
            params.series = Some(series);
        }
        if let Some(client_type) = object
            .get("client_type")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
        {
            params.client_type = Some(client_type.to_owned());
        }
        params
    }

    fn validate(&self) -> Result<(), TaskSpecError> {
        if let Some(times) = self.times
            && times <= 0
        {
            return Err(TaskSpecError::invalid(
                TaskType::Fight,
                format!("times 必须大于 0，收到 {times}"),
            ));
        }
        if self.medicine < 0 {
            return Err(TaskSpecError::invalid(
                TaskType::Fight,
                "medicine 不能为负数",
            ));
        }
        if self.stone < 0 {
            return Err(TaskSpecError::invalid(TaskType::Fight, "stone 不能为负数"));
        }
        if let Some(series) = self.series
            && !(-1..=10).contains(&series)
        {
            return Err(TaskSpecError::invalid(
                TaskType::Fight,
                format!("series（代理指挥连战次数）必须在 -1 到 10 之间，收到 {series}"),
            ));
        }
        Ok(())
    }

    fn params_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("stage".to_owned(), json!(self.stage));

        if let Some(times) = self.times {
            object.insert("times".to_owned(), json!(times));
        }
        if self.medicine > 0 {
            object.insert("medicine".to_owned(), json!(self.medicine));
        }
        if self.stone > 0 {
            object.insert("stone".to_owned(), json!(self.stone));
        }
        if let Some(series) = self.series {
            object.insert("series".to_owned(), json!(series));
        }
        if let Some(client_type) = self
            .client_type
            .as_ref()
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
        {
            object.insert("client_type".to_owned(), json!(client_type));
        }

        Value::Object(object)
    }
}

impl StartUpParams {
    fn from_json(value: &Value) -> Self {
        let mut params = Self::default();
        let Some(object) = value.as_object() else {
            return params;
        };
        if let Some(client_type) = object
            .get("client_type")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
        {
            params.client_type = client_type.to_owned();
        }
        if let Some(account_name) = object.get("account_name").and_then(Value::as_str) {
            params.account_name = Some(account_name.to_owned());
        }
        if let Some(enabled) = object.get("start_game_enabled").and_then(Value::as_bool) {
            params.start_game_enabled = enabled;
        }
        params
    }

    fn validate(&self) -> Result<(), TaskSpecError> {
        if self.client_type.trim().is_empty() {
            return Err(TaskSpecError::invalid(
                TaskType::StartUp,
                "client_type 不能为空（例如 Official、Bilibili）",
            ));
        }
        if self
            .account_name
            .as_ref()
            .is_some_and(|name| name.trim().is_empty())
        {
            return Err(TaskSpecError::invalid(
                TaskType::StartUp,
                "account_name 不能为空字符串",
            ));
        }
        Ok(())
    }

    fn params_json(&self) -> Value {
        let mut object = Map::new();
        if let Some(client_type) = Some(self.client_type.trim()).filter(|value| !value.is_empty()) {
            object.insert("client_type".to_owned(), json!(client_type));
        }
        if let Some(account_name) = self
            .account_name
            .as_ref()
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
        {
            object.insert("account_name".to_owned(), json!(account_name));
        }
        object.insert(
            "start_game_enabled".to_owned(),
            json!(self.start_game_enabled),
        );

        Value::Object(object)
    }
}

const STARTUP_KEYS: &[&str] = &["client_type", "account_name", "start_game_enabled"];
const FIGHT_KEYS: &[&str] = &[
    "stage",
    "times",
    "medicine",
    "stone",
    "series",
    "client_type",
];
const INFRAST_KEYS: &[&str] = &[
    "facility",
    "drones",
    "mode",
    "threshold",
    "replenish",
    "dorm_notstationed_enabled",
    "dorm_trust_enabled",
    "reception_message_board",
    "reception_clue_exchange",
    "reception_clue_collect",
    "continue_training",
];
const RECRUIT_KEYS: &[&str] = &[
    "refresh",
    "force_refresh",
    "select",
    "confirm",
    "times",
    "set_time",
    "expedite",
    "preserve_tags",
    "recruitment_time",
];
const MALL_KEYS: &[&str] = &[
    "shopping",
    "buy_first",
    "blacklist",
    "only_buy_discount",
    "visit_friends",
    "reserve_max_credit",
    "force_shopping_if_credit_full",
    "credit_fight",
];
const AWARD_KEYS: &[&str] = &[
    "award",
    "mail",
    "recruit",
    "orundum",
    "mining",
    "specialaccess",
];

/// How an `Infrast` task rotates shifts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InfrastMode {
    /// MaaCore's normal shift change (`mode: 0`).
    #[default]
    Default,
    /// In-game rotation with operator rest (`mode: 20000`).
    Rotation,
}

impl InfrastMode {
    pub const fn code(self) -> i32 {
        match self {
            Self::Default => 0,
            Self::Rotation => 20_000,
        }
    }

    pub fn parse(code: i64) -> Option<Self> {
        match code {
            0 => Some(Self::Default),
            20_000 => Some(Self::Rotation),
            _ => None,
        }
    }
}

/// What an `Infrast` task spends drones on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DroneUse {
    #[default]
    Money,
    NotUse,
    SyntheticJade,
    CombatRecord,
    PureGold,
    OriginStone,
    Chip,
}

impl DroneUse {
    pub const ALL: [DroneUse; 7] = [
        DroneUse::Money,
        DroneUse::NotUse,
        DroneUse::SyntheticJade,
        DroneUse::CombatRecord,
        DroneUse::PureGold,
        DroneUse::OriginStone,
        DroneUse::Chip,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Money => "Money",
            Self::NotUse => "_NotUse",
            Self::SyntheticJade => "SyntheticJade",
            Self::CombatRecord => "CombatRecord",
            Self::PureGold => "PureGold",
            Self::OriginStone => "OriginStone",
            Self::Chip => "Chip",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "Money" => Some(Self::Money),
            "_NotUse" => Some(Self::NotUse),
            "SyntheticJade" => Some(Self::SyntheticJade),
            "CombatRecord" => Some(Self::CombatRecord),
            "PureGold" => Some(Self::PureGold),
            "OriginStone" => Some(Self::OriginStone),
            "Chip" => Some(Self::Chip),
            _ => None,
        }
    }
}

/// `Infrast` parameters M1 exposes: rotation mode, facility order, drones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfrastParams {
    pub mode: InfrastMode,
    pub facility: Vec<String>,
    pub drones: DroneUse,
}

impl Default for InfrastParams {
    fn default() -> Self {
        Self {
            mode: InfrastMode::Default,
            facility: DEFAULT_FACILITY_ORDER
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
            drones: DroneUse::Money,
        }
    }
}

impl InfrastParams {
    fn from_json(value: &Value) -> Self {
        let mut params = Self::default();
        let Some(object) = value.as_object() else {
            return params;
        };
        if let Some(mode) = object
            .get("mode")
            .and_then(Value::as_i64)
            .and_then(InfrastMode::parse)
        {
            params.mode = mode;
        }
        if let Some(facility) = object.get("facility").and_then(Value::as_array) {
            let names: Vec<String> = facility
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            if !names.is_empty() {
                params.facility = names;
            }
        }
        if let Some(drones) = object
            .get("drones")
            .and_then(Value::as_str)
            .and_then(DroneUse::parse)
        {
            params.drones = drones;
        }
        params
    }

    fn validate(&self) -> Result<(), TaskSpecError> {
        if self.facility.is_empty() {
            return Err(TaskSpecError::invalid(
                TaskType::Infrast,
                "facility 不能为空",
            ));
        }
        let mut seen = HashSet::new();
        for name in &self.facility {
            if !seen.insert(name) {
                return Err(TaskSpecError::invalid(
                    TaskType::Infrast,
                    format!("facility 不能重复：{name}"),
                ));
            }
        }
        Ok(())
    }

    fn params_json(&self) -> Value {
        json!({
            "facility": self.facility,
            "drones": self.drones.as_str(),
            "mode": self.mode.code(),
            "threshold": 0.3,
            "replenish": true,
            "dorm_notstationed_enabled": true,
            "dorm_trust_enabled": true,
            "reception_message_board": true,
            "reception_clue_exchange": true,
            "reception_clue_collect": true,
            "continue_training": false,
        })
    }
}

/// `Recruit` parameters M1 exposes: how many recruits, confirm 4★+.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecruitParams {
    pub times: i32,
    /// Checked: confirm `[4, 5, 6]`; unchecked: also confirm 3★.
    pub confirm_four_star: bool,
}

impl Default for RecruitParams {
    fn default() -> Self {
        Self {
            times: 4,
            confirm_four_star: true,
        }
    }
}

impl RecruitParams {
    fn from_json(value: &Value) -> Self {
        let mut params = Self::default();
        let Some(object) = value.as_object() else {
            return params;
        };
        if let Some(times) = object
            .get("times")
            .and_then(Value::as_i64)
            .and_then(|value| i32::try_from(value).ok())
        {
            // Keep an out-of-range value so `validate` can reject it instead
            // of silently editing the user's config on load.
            params.times = times;
        }
        if let Some(confirm) = object.get("confirm").and_then(Value::as_array) {
            let stars: Vec<i64> = confirm.iter().filter_map(Value::as_i64).collect();
            if !stars.is_empty() {
                params.confirm_four_star = stars.iter().all(|star| *star >= 4);
            }
        }
        params
    }

    fn validate(&self) -> Result<(), TaskSpecError> {
        if self.times <= 0 {
            return Err(TaskSpecError::invalid(
                TaskType::Recruit,
                "times 必须大于 0",
            ));
        }
        Ok(())
    }

    fn params_json(&self) -> Value {
        let confirm = if self.confirm_four_star {
            vec![4, 5, 6]
        } else {
            vec![3, 4, 5, 6]
        };
        json!({
            "refresh": true,
            "force_refresh": true,
            "select": [4, 5, 6],
            "confirm": confirm,
            "times": self.times,
            "set_time": true,
            "expedite": false,
            "preserve_tags": [],
            "recruitment_time": {"3": 540, "4": 540, "5": 540, "6": 540},
        })
    }
}

/// `Mall` parameters M1 exposes: only discounted goods, visit friends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MallParams {
    pub only_buy_discount: bool,
    pub visit_friends: bool,
}

impl Default for MallParams {
    fn default() -> Self {
        Self {
            only_buy_discount: false,
            visit_friends: true,
        }
    }
}

impl MallParams {
    fn from_json(value: &Value) -> Self {
        let mut params = Self::default();
        let Some(object) = value.as_object() else {
            return params;
        };
        if let Some(only) = object.get("only_buy_discount").and_then(Value::as_bool) {
            params.only_buy_discount = only;
        }
        if let Some(visit) = object.get("visit_friends").and_then(Value::as_bool) {
            params.visit_friends = visit;
        }
        params
    }

    fn params_json(&self) -> Value {
        json!({
            "shopping": true,
            "buy_first": ["招聘许可"],
            "blacklist": ["碳", "家具", "加急许可"],
            "only_buy_discount": self.only_buy_discount,
            "visit_friends": self.visit_friends,
            "reserve_max_credit": false,
            "force_shopping_if_credit_full": false,
            "credit_fight": false,
        })
    }
}

/// `Award` parameters M1 exposes: daily/weekly tasks, mail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwardParams {
    pub award: bool,
    pub mail: bool,
}

impl Default for AwardParams {
    fn default() -> Self {
        Self {
            award: true,
            mail: false,
        }
    }
}

impl AwardParams {
    fn from_json(value: &Value) -> Self {
        let mut params = Self::default();
        let Some(object) = value.as_object() else {
            return params;
        };
        if let Some(award) = object.get("award").and_then(Value::as_bool) {
            params.award = award;
        }
        if let Some(mail) = object.get("mail").and_then(Value::as_bool) {
            params.mail = mail;
        }
        params
    }

    fn params_json(&self) -> Value {
        json!({
            "award": self.award,
            "mail": self.mail,
            "recruit": false,
            "orundum": false,
            "mining": false,
            "specialaccess": false,
        })
    }
}

/// One appendable task, already typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskSpec {
    StartUp(StartUpParams),
    Fight(FightParams),
    Infrast(InfrastParams),
    Recruit(RecruitParams),
    Mall(MallParams),
    Award(AwardParams),
}

impl TaskSpec {
    pub fn task_type(&self) -> TaskType {
        match self {
            Self::StartUp(_) => TaskType::StartUp,
            Self::Fight(_) => TaskType::Fight,
            Self::Infrast(_) => TaskType::Infrast,
            Self::Recruit(_) => TaskType::Recruit,
            Self::Mall(_) => TaskType::Mall,
            Self::Award(_) => TaskType::Award,
        }
    }

    /// The fixed defaults a fresh queue card starts with.
    pub fn default_for(task: TaskType) -> Self {
        match task {
            TaskType::StartUp => Self::StartUp(StartUpParams::default()),
            TaskType::Fight => Self::Fight(FightParams::default_for_queue()),
            TaskType::Infrast => Self::Infrast(InfrastParams::default()),
            TaskType::Recruit => Self::Recruit(RecruitParams::default()),
            TaskType::Mall => Self::Mall(MallParams::default()),
            TaskType::Award => Self::Award(AwardParams::default()),
        }
    }

    /// Read a task from stored JSON parameters.
    ///
    /// Missing or mistyped fields fall back to the task's defaults, so an
    /// older or hand-edited config never prevents the queue from loading.
    /// Unknown keys are preserved by [`TaskSpec::merge_params`].
    pub fn from_params(task: TaskType, params: &Value) -> Self {
        match task {
            TaskType::StartUp => Self::StartUp(StartUpParams::from_json(params)),
            TaskType::Fight => Self::Fight(FightParams::from_json(params)),
            TaskType::Infrast => Self::Infrast(InfrastParams::from_json(params)),
            TaskType::Recruit => Self::Recruit(RecruitParams::from_json(params)),
            TaskType::Mall => Self::Mall(MallParams::from_json(params)),
            TaskType::Award => Self::Award(AwardParams::from_json(params)),
        }
    }

    /// Fold this task's fields into an existing `params` object, keeping keys
    /// this client does not manage (forward compatibility).
    pub fn merge_params(&self, existing: &Value) -> Value {
        let mut object = existing.as_object().cloned().unwrap_or_default();
        for key in self.managed_keys() {
            object.remove(*key);
        }
        if let Value::Object(typed) = self.params_json() {
            object.extend(typed);
        }
        Value::Object(object)
    }

    /// Keys serialized by this task type, i.e. the ones an edit owns.
    fn managed_keys(&self) -> &'static [&'static str] {
        match self {
            Self::StartUp(_) => STARTUP_KEYS,
            Self::Fight(_) => FIGHT_KEYS,
            Self::Infrast(_) => INFRAST_KEYS,
            Self::Recruit(_) => RECRUIT_KEYS,
            Self::Mall(_) => MALL_KEYS,
            Self::Award(_) => AWARD_KEYS,
        }
    }

    /// Reject combinations the core would either reject or misuse.
    pub fn validate(&self) -> Result<(), TaskSpecError> {
        match self {
            Self::StartUp(params) => params.validate(),
            Self::Fight(params) => params.validate(),
            Self::Infrast(params) => params.validate(),
            Self::Recruit(params) => params.validate(),
            Self::Mall(_) | Self::Award(_) => Ok(()),
        }
    }

    /// Parameters exactly as serialized for `AsstAppendTask`.
    pub fn params_json(&self) -> Value {
        match self {
            Self::StartUp(params) => params.params_json(),
            Self::Fight(params) => params.params_json(),
            Self::Infrast(params) => params.params_json(),
            Self::Recruit(params) => params.params_json(),
            Self::Mall(params) => params.params_json(),
            Self::Award(params) => params.params_json(),
        }
    }

    /// Serialized `AsstAppendTask` parameters (a JSON object).
    pub fn params(&self) -> String {
        self.params_json().to_string()
    }

    /// Parse one `--task` spec.
    pub fn parse(text: &str) -> Result<Self, TaskSpecError> {
        let mut parser = Parser::new(text);

        parser.skip_ws();
        let Some(name) = parser.ident() else {
            return Err(TaskSpecError::Empty);
        };
        let Some(task_type) = TaskType::parse(&name) else {
            return Err(TaskSpecError::UnknownTaskType { name });
        };

        parser.skip_ws();
        let fields = if parser.peek() == Some('{') {
            parser.fields()?
        } else {
            Vec::new()
        };

        parser.skip_ws();
        if !parser.at_end() {
            return Err(TaskSpecError::syntax(text, "任务名或 `}` 之后还有多余内容"));
        }

        let spec = match task_type {
            TaskType::StartUp => StartUpParams::from_fields(&fields).map(Self::StartUp),
            TaskType::Fight => FightParams::from_fields(&fields).map(Self::Fight),
            other => return Err(TaskSpecError::UnsupportedTaskType { task: other }),
        }?;
        spec.validate()?;
        Ok(spec)
    }
}

impl fmt::Display for TaskSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.task_type().as_str())
    }
}

impl StartUpParams {
    fn from_fields(fields: &[(String, ParsedValue)]) -> Result<Self, TaskSpecError> {
        let mut params = Self::default();
        for (field, value) in fields {
            match field.as_str() {
                "client_type" => {
                    params.client_type = value.string(TaskType::StartUp, field)?;
                }
                "account_name" => {
                    params.account_name = Some(value.string(TaskType::StartUp, field)?);
                }
                "start_game_enabled" => {
                    params.start_game_enabled = value.boolean(TaskType::StartUp, field)?;
                }
                other => {
                    return Err(TaskSpecError::UnknownField {
                        task: TaskType::StartUp,
                        field: other.to_owned(),
                        supported: "client_type, account_name, start_game_enabled",
                    });
                }
            }
        }
        Ok(params)
    }
}

impl FightParams {
    fn from_fields(fields: &[(String, ParsedValue)]) -> Result<Self, TaskSpecError> {
        let mut params = Self::default();
        for (field, value) in fields {
            match field.as_str() {
                "stage" => params.stage = value.string(TaskType::Fight, field)?.trim().to_owned(),
                "times" => params.times = Some(value.int(TaskType::Fight, field)?),
                "medicine" => params.medicine = value.int(TaskType::Fight, field)?,
                "stone" => params.stone = value.int(TaskType::Fight, field)?,
                "series" => params.series = Some(value.int(TaskType::Fight, field)?),
                "client_type" => {
                    params.client_type = Some(value.string(TaskType::Fight, field)?);
                }
                other => {
                    return Err(TaskSpecError::UnknownField {
                        task: TaskType::Fight,
                        field: other.to_owned(),
                        supported: "stage, times, medicine, stone, series, client_type",
                    });
                }
            }
        }
        if params.stage.trim().is_empty() {
            return Err(TaskSpecError::invalid(
                TaskType::Fight,
                "stage 不能为空（例如 stage=\"1-7\"）；GUI 中的空关卡表示当前/上次",
            ));
        }
        Ok(params)
    }
}

/// Why a task spec could not be parsed or accepted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TaskSpecError {
    #[error("task spec is empty; expected `StartUp` or `Fight{{stage=\"1-7\",times=6}}`")]
    Empty,

    #[error("unknown task type `{name}`; supported: StartUp, Fight")]
    UnknownTaskType { name: String },

    #[error("task type {task} cannot be expressed with --task; configure it in the GUI")]
    UnsupportedTaskType { task: TaskType },

    #[error("invalid task spec: {reason}")]
    Syntax { reason: String },

    #[error("unknown field `{field}` for {task}; supported: {supported}")]
    UnknownField {
        task: TaskType,
        field: String,
        supported: &'static str,
    },

    #[error("field `{field}` of {task} expects {expected}, got {got}")]
    Value {
        task: TaskType,
        field: String,
        expected: &'static str,
        got: String,
    },

    #[error("invalid {task} parameters: {reason}")]
    Invalid { task: TaskType, reason: String },
}

impl TaskSpecError {
    fn syntax(spec: &str, reason: impl Into<String>) -> Self {
        let reason = reason.into();
        Self::Syntax {
            reason: format!("`{spec}`: {reason}"),
        }
    }

    fn invalid(task: TaskType, reason: impl Into<String>) -> Self {
        Self::Invalid {
            task,
            reason: reason.into(),
        }
    }
}

enum ParsedValue {
    String(String),
    Integer(i32),
    Bool(bool),
}

impl ParsedValue {
    fn kind(&self) -> &'static str {
        match self {
            Self::String(_) => "a quoted string",
            Self::Integer(_) => "an integer",
            Self::Bool(_) => "true or false",
        }
    }

    fn got(&self) -> String {
        match self {
            Self::String(value) => format!("\"{value}\""),
            Self::Integer(value) => value.to_string(),
            Self::Bool(value) => value.to_string(),
        }
    }

    fn string(&self, task: TaskType, field: &str) -> Result<String, TaskSpecError> {
        match self {
            Self::String(value) => Ok(value.clone()),
            other => Err(TaskSpecError::Value {
                task,
                field: field.to_owned(),
                expected: other.kind(),
                got: other.got(),
            }),
        }
    }

    fn int(&self, task: TaskType, field: &str) -> Result<i32, TaskSpecError> {
        match self {
            Self::Integer(value) => Ok(*value),
            other => Err(TaskSpecError::Value {
                task,
                field: field.to_owned(),
                expected: other.kind(),
                got: other.got(),
            }),
        }
    }

    fn boolean(&self, task: TaskType, field: &str) -> Result<bool, TaskSpecError> {
        match self {
            Self::Bool(value) => Ok(*value),
            other => Err(TaskSpecError::Value {
                task,
                field: field.to_owned(),
                expected: other.kind(),
                got: other.got(),
            }),
        }
    }
}

struct Parser<'a> {
    input: &'a str,
    position: usize,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Self { input, position: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.input[self.position..]
    }

    fn at_end(&self) -> bool {
        self.position >= self.input.len()
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.position += ch.len_utf8();
        Some(ch)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(ch) if ch.is_whitespace()) {
            self.bump();
        }
    }

    fn ident(&mut self) -> Option<String> {
        let start = self.position;
        let mut chars = self.rest().char_indices();
        let (_, first) = chars.next()?;
        if !(first.is_ascii_alphabetic() || first == '_') {
            return None;
        }
        let mut end = self.position + first.len_utf8();
        for (offset, ch) in chars {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                end = self.position + offset + ch.len_utf8();
            } else {
                break;
            }
        }
        self.position = end;
        Some(self.input[start..end].to_owned())
    }

    fn fields(&mut self) -> Result<Vec<(String, ParsedValue)>, TaskSpecError> {
        let spec = self.input.trim();
        if self.bump() != Some('{') {
            return Err(TaskSpecError::syntax(spec, "expected `{`"));
        }

        let mut fields = Vec::new();
        loop {
            self.skip_ws();
            match self.peek() {
                Some('}') => {
                    self.bump();
                    return Ok(fields);
                }
                None => return Err(TaskSpecError::syntax(spec, "unclosed `{`")),
                _ => {}
            }

            let Some(field) = self.ident() else {
                return Err(TaskSpecError::syntax(spec, "expected a field name"));
            };
            self.skip_ws();
            if self.bump() != Some('=') {
                return Err(TaskSpecError::syntax(
                    spec,
                    format!("field `{field}` is missing `=`"),
                ));
            }
            self.skip_ws();
            let value = self.value(spec)?;

            if fields.iter().any(|(existing, _)| existing == &field) {
                return Err(TaskSpecError::syntax(
                    spec,
                    format!("field `{field}` is set more than once"),
                ));
            }
            fields.push((field, value));

            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some('}') => {}
                Some(other) => {
                    return Err(TaskSpecError::syntax(
                        spec,
                        format!("expected `,` or `}}` after a field, got `{other}`"),
                    ));
                }
                None => return Err(TaskSpecError::syntax(spec, "unclosed `{`")),
            }
        }
    }

    fn value(&mut self, spec: &str) -> Result<ParsedValue, TaskSpecError> {
        match self.peek() {
            Some('"' | '\'') => self.quoted(spec).map(ParsedValue::String),
            Some(_) => {
                let start = self.position;
                while matches!(self.peek(), Some(ch) if !matches!(ch, ',' | '}' | ' ') && !ch.is_whitespace())
                {
                    self.bump();
                }
                let token = &self.input[start..self.position];
                if token.is_empty() {
                    return Err(TaskSpecError::syntax(spec, "expected a value"));
                }
                match token {
                    "true" => Ok(ParsedValue::Bool(true)),
                    "false" => Ok(ParsedValue::Bool(false)),
                    _ => token.parse::<i64>().map_or_else(
                        |_| {
                            Err(TaskSpecError::syntax(
                                spec,
                                format!(
                                    "unquoted value `{token}`; strings need double quotes, numbers and booleans do not"
                                ),
                            ))
                        },
                        |value| {
                            i32::try_from(value).map(ParsedValue::Integer).map_err(|_| {
                                TaskSpecError::syntax(
                                    spec,
                                    format!("integer `{value}` does not fit in a 32-bit field"),
                                )
                            })
                        },
                    ),
                }
            }
            None => Err(TaskSpecError::syntax(spec, "expected a value")),
        }
    }

    fn quoted(&mut self, spec: &str) -> Result<String, TaskSpecError> {
        let Some(quote) = self.bump() else {
            return Err(TaskSpecError::syntax(spec, "unterminated string"));
        };
        let mut value = String::new();

        loop {
            let Some(ch) = self.bump() else {
                return Err(TaskSpecError::syntax(spec, "unterminated string"));
            };
            if ch == quote {
                return Ok(value);
            }
            if ch != '\\' {
                value.push(ch);
                continue;
            }
            let Some(escaped) = self.bump() else {
                return Err(TaskSpecError::syntax(spec, "unterminated escape"));
            };
            value.push(match escaped {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                '\\' => '\\',
                '"' => '"',
                '\'' => '\'',
                other => other,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_defaults_launch_the_official_client() {
        let spec = TaskSpec::parse("StartUp").expect("valid");

        assert_eq!(spec.task_type(), TaskType::StartUp);
        let TaskSpec::StartUp(params) = &spec else {
            panic!("expected StartUp");
        };
        assert_eq!(params.client_type, "Official");
        assert!(params.start_game_enabled);
        assert_eq!(
            spec.params_json(),
            json!({"client_type": "Official", "start_game_enabled": true})
        );
    }

    #[test]
    fn startup_fields_are_typed() {
        let spec = TaskSpec::parse(
            r#"StartUp { client_type = "Bilibili", account_name = "doctor", start_game_enabled = false }"#,
        )
        .expect("valid");

        assert_eq!(
            spec.params_json(),
            json!({
                "client_type": "Bilibili",
                "account_name": "doctor",
                "start_game_enabled": false,
            })
        );
    }

    #[test]
    fn fight_acceptance_spec_serializes_stage_and_times() {
        let spec = TaskSpec::parse(r#"Fight{stage="1-7",times=6}"#).expect("valid");

        assert_eq!(spec.task_type(), TaskType::Fight);
        assert_eq!(spec.params(), r#"{"stage":"1-7","times":6}"#);
        assert_eq!(spec.params_json(), json!({"stage": "1-7", "times": 6}));
    }

    #[test]
    fn fight_expresses_medicine_stone_and_auto_battle() {
        let medicine =
            TaskSpec::parse(r#"Fight{stage="CE-6",times=3,medicine=2,series=6}"#).expect("valid");
        assert_eq!(
            medicine.params_json(),
            json!({"stage": "CE-6", "times": 3, "medicine": 2, "series": 6})
        );

        let stone = TaskSpec::parse(r#"Fight{stage="1-7",stone=2,series=-1}"#).expect("valid");
        assert_eq!(
            stone.params_json(),
            json!({"stage": "1-7", "stone": 2, "series": -1})
        );
    }

    #[test]
    fn fight_without_times_runs_until_stopped() {
        let spec = TaskSpec::parse(r#"Fight{stage="1-7"}"#).expect("valid");
        assert_eq!(spec.params_json(), json!({"stage": "1-7"}));
    }

    #[test]
    fn strings_accept_single_quotes_and_escapes() {
        let spec = TaskSpec::parse(r#"Fight{stage='1-7',client_type="Official"}"#).expect("valid");
        assert_eq!(
            spec.params_json(),
            json!({"stage": "1-7", "client_type": "Official"})
        );
    }

    #[test]
    fn an_empty_stage_is_rejected_by_the_cli_syntax() {
        let error = TaskSpec::parse(r#"Fight{stage="",times=6}"#).expect_err("must fail");
        assert!(matches!(
            error,
            TaskSpecError::Invalid {
                task: TaskType::Fight,
                ..
            }
        ));
        assert!(error.to_string().contains("stage"));
    }

    #[test]
    fn zero_or_negative_times_are_rejected_locally() {
        for spec in [
            r#"Fight{stage="1-7",times=0}"#,
            r#"Fight{stage="1-7",times=-1}"#,
        ] {
            let error = TaskSpec::parse(spec).expect_err("must fail");
            assert!(error.to_string().contains("times"), "{error}");
        }
    }

    #[test]
    fn medicine_and_stone_can_be_used_together_in_the_queue() {
        let spec = TaskSpec::Fight(FightParams {
            stage: String::new(),
            times: Some(1),
            medicine: 1,
            stone: 1,
            series: Some(0),
            client_type: None,
        });
        assert_eq!(spec.validate(), Ok(()));
        assert_eq!(
            spec.params_json(),
            json!({"stage": "", "times": 1, "medicine": 1, "stone": 1, "series": 0})
        );
    }

    #[test]
    fn out_of_range_series_is_rejected_locally() {
        for spec in [
            r#"Fight{stage="1-7",series=-2}"#,
            r#"Fight{stage="1-7",series=11}"#,
        ] {
            let error = TaskSpec::parse(spec).expect_err("must fail");
            assert!(error.to_string().contains("series"), "{error}");
        }
    }

    #[test]
    fn unknown_types_fields_and_values_are_rejected() {
        assert!(matches!(
            TaskSpec::parse("Roguelike"),
            Err(TaskSpecError::UnknownTaskType { .. })
        ));
        assert!(matches!(
            TaskSpec::parse("Recruit"),
            Err(TaskSpecError::UnsupportedTaskType {
                task: TaskType::Recruit
            })
        ));
        assert!(matches!(
            TaskSpec::parse(r#"Fight{bogus=1}"#),
            Err(TaskSpecError::UnknownField { .. })
        ));
        assert!(matches!(
            TaskSpec::parse(r#"Fight{stage=1-7}"#),
            Err(TaskSpecError::Syntax { .. })
        ));
        assert!(matches!(
            TaskSpec::parse(r#"Fight{stage="1-7"times=6}"#),
            Err(TaskSpecError::Syntax { .. })
        ));
        assert!(matches!(
            TaskSpec::parse(r#"Fight{stage="1-7",stage="1-6"}"#),
            Err(TaskSpecError::Syntax { .. })
        ));
        assert!(matches!(TaskSpec::parse(""), Err(TaskSpecError::Empty)));
        assert!(matches!(
            TaskSpec::parse("Fight"),
            Err(TaskSpecError::Invalid { .. })
        ));
    }

    #[test]
    fn the_default_queue_is_the_six_cards_in_order() {
        assert_eq!(
            TaskType::DEFAULT_QUEUE.map(TaskType::as_str),
            ["StartUp", "Fight", "Infrast", "Recruit", "Mall", "Award"]
        );

        for task in TaskType::ALL {
            let spec = TaskSpec::default_for(task);
            assert_eq!(spec.task_type(), task);
            assert_eq!(spec.validate(), Ok(()), "{task}");
            assert!(spec.params_json().is_object(), "{task}");
        }
    }

    #[test]
    fn recruit_defaults_match_the_core_contract() {
        let spec = TaskSpec::default_for(TaskType::Recruit);
        assert_eq!(
            spec.params_json(),
            json!({
                "refresh": true,
                "force_refresh": true,
                "select": [4, 5, 6],
                "confirm": [4, 5, 6],
                "times": 4,
                "set_time": true,
                "expedite": false,
                "preserve_tags": [],
                "recruitment_time": {"3": 540, "4": 540, "5": 540, "6": 540},
            })
        );

        let relaxed = TaskSpec::Recruit(RecruitParams {
            confirm_four_star: false,
            ..RecruitParams::default()
        });
        assert_eq!(relaxed.params_json()["confirm"], json!([3, 4, 5, 6]));
    }

    #[test]
    fn infrast_defaults_match_the_core_contract() {
        let spec = TaskSpec::default_for(TaskType::Infrast);
        let params = spec.params_json();
        assert_eq!(params["mode"], json!(0));
        assert_eq!(params["drones"], json!("Money"));
        assert_eq!(params["facility"], json!(DEFAULT_FACILITY_ORDER));
        assert_eq!(params["threshold"], json!(0.3));
        assert_eq!(params["replenish"], json!(true));
        assert_eq!(params["dorm_notstationed_enabled"], json!(true));
        assert_eq!(params["dorm_trust_enabled"], json!(true));
        assert_eq!(params["reception_message_board"], json!(true));
        assert_eq!(params["reception_clue_exchange"], json!(true));
        assert_eq!(params["continue_training"], json!(false));

        let rotation = TaskSpec::Infrast(InfrastParams {
            mode: InfrastMode::Rotation,
            drones: DroneUse::PureGold,
            ..InfrastParams::default()
        });
        let params = rotation.params_json();
        assert_eq!(params["mode"], json!(20_000));
        assert_eq!(params["drones"], json!("PureGold"));
    }

    #[test]
    fn mall_and_award_defaults_match_the_core_contract() {
        assert_eq!(
            TaskSpec::default_for(TaskType::Mall).params_json(),
            json!({
                "shopping": true,
                "buy_first": ["招聘许可"],
                "blacklist": ["碳", "家具", "加急许可"],
                "only_buy_discount": false,
                "visit_friends": true,
                "reserve_max_credit": false,
                "force_shopping_if_credit_full": false,
                "credit_fight": false,
            })
        );
        assert_eq!(
            TaskSpec::default_for(TaskType::Award).params_json(),
            json!({
                "award": true,
                "mail": false,
                "recruit": false,
                "orundum": false,
                "mining": false,
                "specialaccess": false,
            })
        );
    }

    #[test]
    fn stored_params_load_into_typed_fields_and_ignore_unknown_keys() {
        let spec = TaskSpec::from_params(
            TaskType::Fight,
            &json!({"stage": "CE-6", "times": 3, "series": -1, "bogus": true}),
        );
        assert_eq!(
            spec.params_json(),
            json!({"stage": "CE-6", "times": 3, "series": -1})
        );

        let recruit = TaskSpec::from_params(TaskType::Recruit, &json!({"times": 2}));
        let TaskSpec::Recruit(params) = recruit else {
            panic!("expected Recruit");
        };
        assert_eq!(params.times, 2);
        assert!(params.confirm_four_star);

        let fallback = TaskSpec::from_params(TaskType::Mall, &json!({"visit_friends": "yes"}));
        assert_eq!(
            fallback.params_json(),
            TaskSpec::default_for(TaskType::Mall).params_json()
        );
    }

    #[test]
    fn merging_params_keeps_keys_this_client_does_not_manage() {
        let spec = TaskSpec::from_params(TaskType::Mall, &json!({"visit_friends": false}));
        let merged = spec.merge_params(&json!({
            "visit_friends": true,
            "shopping": false,
            "future_key": 7,
        }));
        assert_eq!(merged["visit_friends"], json!(false));
        assert_eq!(merged["shopping"], json!(true));
        assert_eq!(merged["future_key"], json!(7));
    }

    #[test]
    fn programmatic_params_are_validated_before_reaching_the_core() {
        let invalid = TaskSpec::Fight(FightParams {
            stage: "1-7".to_owned(),
            times: Some(0),
            ..FightParams::default()
        });
        assert!(invalid.validate().is_err());

        let negative_medicine = TaskSpec::Fight(FightParams {
            stage: "1-7".to_owned(),
            medicine: -1,
            ..FightParams::default()
        });
        assert!(negative_medicine.validate().is_err());

        let valid = TaskSpec::Fight(FightParams::new("1-7", 6));
        assert_eq!(valid.validate(), Ok(()));
    }

    #[test]
    fn recruit_times_must_be_positive_and_confirmation_follows_the_checkbox() {
        for times in [0, -1] {
            let spec = TaskSpec::from_params(TaskType::Recruit, &json!({ "times": times }));
            assert!(spec.validate().is_err(), "times={times} must be rejected");
        }

        let valid = TaskSpec::from_params(TaskType::Recruit, &json!({ "times": 1 }));
        assert_eq!(valid.validate(), Ok(()));
        assert_eq!(valid.params_json()["times"], json!(1));

        let confirmed = TaskSpec::Recruit(RecruitParams {
            times: 7,
            confirm_four_star: true,
        });
        assert_eq!(confirmed.params_json()["confirm"], json!([4, 5, 6]));

        let relaxed = TaskSpec::Recruit(RecruitParams {
            times: 7,
            confirm_four_star: false,
        });
        assert_eq!(relaxed.params_json()["confirm"], json!([3, 4, 5, 6]));
    }

    #[test]
    fn infrast_rejects_empty_and_duplicate_facilities() {
        let empty = TaskSpec::Infrast(InfrastParams {
            facility: Vec::new(),
            ..InfrastParams::default()
        });
        assert!(empty.validate().is_err());

        let duplicate = TaskSpec::Infrast(InfrastParams {
            facility: vec!["Power".to_owned(), "Trade".to_owned(), "Power".to_owned()],
            ..InfrastParams::default()
        });
        assert!(duplicate.validate().is_err());

        assert_eq!(TaskSpec::default_for(TaskType::Infrast).validate(), Ok(()));
    }

    #[test]
    fn infrast_mode_and_drones_use_the_core_vocabulary() {
        assert_eq!(InfrastMode::parse(0), Some(InfrastMode::Default));
        assert_eq!(InfrastMode::parse(20_000), Some(InfrastMode::Rotation));
        assert_eq!(InfrastMode::parse(10_000), None);
        assert_eq!(InfrastMode::Default.code(), 0);
        assert_eq!(InfrastMode::Rotation.code(), 20_000);

        let expected = [
            "Money",
            "_NotUse",
            "SyntheticJade",
            "CombatRecord",
            "PureGold",
            "OriginStone",
            "Chip",
        ];
        let actual: Vec<&str> = DroneUse::ALL.iter().map(|drone| drone.as_str()).collect();
        assert_eq!(actual, expected);
        for drone in DroneUse::ALL {
            assert_eq!(DroneUse::parse(drone.as_str()), Some(drone));
        }
        assert_eq!(DroneUse::parse("Unknown"), None);
    }

    #[test]
    fn infrast_facility_order_round_trips_through_params() {
        let order = vec!["Trade".to_owned(), "Power".to_owned(), "Dorm".to_owned()];
        let spec = TaskSpec::Infrast(InfrastParams {
            facility: order.clone(),
            drones: DroneUse::PureGold,
            mode: InfrastMode::Rotation,
        });
        let json = spec.params_json();
        assert_eq!(json["facility"], json!(order));
        assert_eq!(json["drones"], json!("PureGold"));
        assert_eq!(json["mode"], json!(20_000));

        let reloaded = TaskSpec::from_params(TaskType::Infrast, &json);
        assert_eq!(reloaded, spec);
    }

    #[test]
    fn the_four_editable_cards_start_out_valid() {
        for task in [
            TaskType::Recruit,
            TaskType::Infrast,
            TaskType::Mall,
            TaskType::Award,
        ] {
            assert_eq!(TaskSpec::default_for(task).validate(), Ok(()), "{task}");
        }
    }
}

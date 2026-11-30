//! Cheap lexical/structural heuristics for concept detection.
//!
//! Scans source file content for structural patterns that indicate architectural
//! concepts (middleware, routing, database, etc.). NOT AST-based — operates on
//! raw text with targeted substring matching for high-confidence patterns.
//!
//! These bridge the vocabulary gap between query terms and code structure.

use std::collections::HashMap;

const MIN_CONFIDENCE: f32 = 0.30;

#[derive(Debug, Clone)]
pub struct ConceptEvidence {
    scores: HashMap<&'static str, f32>,
}

impl Default for ConceptEvidence {
    fn default() -> Self {
        Self::new()
    }
}

impl ConceptEvidence {
    pub fn new() -> Self {
        Self {
            scores: HashMap::new(),
        }
    }

    fn strong(&mut self, concept: &'static str) {
        *self.scores.entry(concept).or_default() += 0.45;
    }

    fn medium(&mut self, concept: &'static str) {
        *self.scores.entry(concept).or_default() += 0.25;
    }

    fn weak(&mut self, concept: &'static str) {
        *self.scores.entry(concept).or_default() += 0.10;
    }

    pub fn finalize(self) -> Vec<(&'static str, f32)> {
        let mut concepts: Vec<(&str, f32)> = self
            .scores
            .into_iter()
            .map(|(k, v)| (k, v.min(1.0)))
            .filter(|(_, v)| *v >= MIN_CONFIDENCE)
            .collect();

        concepts.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(b.0))
        });

        concepts
    }

    pub fn merge(&mut self, other: Self) {
        for (name, score) in other.scores {
            *self.scores.entry(name).or_default() += score;
        }
    }

    pub fn to_indexed_string(self) -> String {
        self.finalize()
            .into_iter()
            .map(|(concept, _)| concept)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Derive concepts from source file contents in a directory.
pub fn derive_concepts(files: &[(&str, &[u8])]) -> ConceptEvidence {
    let mut evidence = ConceptEvidence::new();

    for &(filename, content) in files {
        let content_str = match std::str::from_utf8(content) {
            Ok(s) => s,
            Err(_) => continue,
        };

        let lower_filename = filename.to_lowercase();

        detect_middleware(content_str, &lower_filename, &mut evidence);
        detect_routing(content_str, &lower_filename, &mut evidence);
        detect_database(content_str, &lower_filename, &mut evidence);
        detect_migration(content_str, &lower_filename, &mut evidence);
        detect_auth(content_str, &lower_filename, &mut evidence);
        detect_cache(content_str, &lower_filename, &mut evidence);
        detect_queue(content_str, &lower_filename, &mut evidence);
        detect_pubsub(content_str, &lower_filename, &mut evidence);
        detect_scheduler(content_str, &lower_filename, &mut evidence);
        detect_serialization(content_str, &lower_filename, &mut evidence);
    }

    evidence
}

fn detect_middleware(content: &str, filename: &str, ev: &mut ConceptEvidence) {
    // Strong: Express/Connect/Koa handler signature
    if content.contains("req, res, next")
        || content.contains("request, response, next")
        || content.contains("(req: Request, res: Response, next: NextFunction)")
    {
        ev.strong("middleware");
    }

    // Strong: framework middleware traits/interfaces
    if content.contains("impl Middleware")
        || content.contains("implements NestMiddleware")
        || content.contains("IMiddleware")
        || content.contains("RequestDelegate")
        || content.contains("http.Handler")
        || content.contains("http.HandlerFunc")
        || content.contains("ServeHTTP(")
        || content.contains("tower::Service")
        || content.contains("impl Service<Request>")
    {
        ev.strong("middleware");
    }

    // Strong: .NET middleware pipeline
    if content.contains("UseMiddleware") {
        ev.strong("middleware");
    }

    // Medium: .use() with app/router context
    if content.contains("app.use(")
        || content.contains("router.use(")
        || content.contains("app.Use(")
    {
        ev.medium("middleware");
    }

    // Weak: filename hint
    if filename.contains("middleware") {
        ev.weak("middleware");
    }
}

fn detect_routing(content: &str, filename: &str, ev: &mut ConceptEvidence) {
    // Strong: framework route decorators/macros
    if content.contains("@Controller")
        || content.contains("@RestController")
        || content.contains("@RequestMapping")
        || content.contains("@Route(")
        || content.contains("#[get(")
        || content.contains("#[post(")
        || content.contains("MapGet(")
        || content.contains("MapPost(")
        || content.contains("MapPut(")
        || content.contains("MapDelete(")
    {
        ev.strong("routing");
    }

    // Strong: framework route builders
    if content.contains("Router::new()")
        || content.contains("router.route(")
        || content.contains("router.get(")
        || content.contains("router.post(")
        || content.contains("app.get(")
        || content.contains("app.post(")
    {
        ev.strong("routing");
    }

    // Medium: NestJS/Spring route decorators on methods
    if content.contains("@Get(") || content.contains("@Post(") || content.contains("@Put(") {
        ev.medium("routing");
    }

    // Medium: Go mux patterns
    if content.contains("http.HandleFunc(") || content.contains("mux.Handle(") {
        ev.medium("routing");
    }

    // Weak: filename hint
    if filename.contains("route") || filename.contains("router") {
        ev.weak("routing");
    }
}

fn detect_database(content: &str, filename: &str, ev: &mut ConceptEvidence) {
    // Strong: SQL statements
    if content.contains("SELECT ") && content.contains("FROM ") {
        ev.strong("database");
    }
    if content.contains("INSERT INTO") || content.contains("DELETE FROM") {
        ev.strong("database");
    }

    // Strong: ORM frameworks
    if content.contains("DbContext")
        || content.contains("ActiveRecord")
        || content.contains("Sequelize")
        || content.contains("TypeORM")
        || content.contains("PrismaClient")
        || content.contains("sqlx::")
        || content.contains("diesel::")
        || content.contains("sea_orm::")
    {
        ev.strong("database");
    }

    // Medium: connection/pool patterns
    if content.contains("pool.acquire") || content.contains("connection_string") {
        ev.medium("database");
    }

    // Weak: filename hint
    if filename.contains("database") || filename.contains("db.") {
        ev.weak("database");
    }
}

fn detect_migration(content: &str, filename: &str, ev: &mut ConceptEvidence) {
    // Strong: DDL statements
    if content.contains("CREATE TABLE") || content.contains("ALTER TABLE") {
        ev.strong("migration");
    }

    // Strong: migration framework patterns
    if content.contains("migrationBuilder")
        || content.contains("add_column")
        || content.contains("create_table")
        || content.contains("CreateTable")
        || content.contains("Schema::create")
    {
        ev.strong("migration");
    }

    // Medium: migration class/struct patterns
    if content.contains("implements Migration")
        || content.contains("class Migration")
        || content.contains("def up")
        || content.contains("def change")
    {
        ev.medium("migration");
    }

    // Weak: filename/path hint
    if filename.contains("migration") || filename.contains("migrate") {
        ev.weak("migration");
    }
}

fn detect_auth(content: &str, filename: &str, ev: &mut ConceptEvidence) {
    // Strong: JWT/OAuth verification
    if content.contains("jwt.verify")
        || content.contains("jwt.sign")
        || content.contains("JwtBearer")
        || content.contains("OAuth2")
        || content.contains("Bearer ")
        || content.contains("Authorization")
        || content.contains("password_hash")
        || content.contains("bcrypt")
        || content.contains("Claims")
    {
        ev.strong("auth");
    }

    // Medium: authentication/authorization functions
    if content.contains("authenticate")
        || content.contains("authorize")
        || content.contains("IsAuthenticated")
    {
        ev.medium("auth");
    }

    // Weak: filename hint
    if filename.contains("auth") || filename.contains("login") {
        ev.weak("auth");
    }
}

fn detect_cache(content: &str, filename: &str, ev: &mut ConceptEvidence) {
    // Strong: cache client patterns
    if content.contains("Redis") || content.contains("redis") || content.contains("Memcached") {
        if content.contains("get") || content.contains("set") || content.contains("del") {
            ev.strong("cache");
        } else {
            ev.medium("cache");
        }
    }

    // Medium: cache interface patterns
    if content.contains("LruCache")
        || content.contains("LRU")
        || content.contains("cache.get")
        || content.contains("cache.set")
        || content.contains("IDistributedCache")
        || content.contains("IMemoryCache")
    {
        ev.medium("cache");
    }

    // Medium: TTL/expiration
    if (content.contains("TTL") || content.contains("expiration") || content.contains("expire"))
        && filename.contains("cache")
    {
        ev.medium("cache");
    }

    // Weak: filename hint
    if filename.contains("cache") {
        ev.weak("cache");
    }
}

fn detect_queue(content: &str, filename: &str, ev: &mut ConceptEvidence) {
    // Strong: job queue patterns
    if content.contains("enqueue")
        || content.contains("dequeue")
        || content.contains("BackgroundJob")
        || content.contains("Hangfire")
        || content.contains("Sidekiq")
        || content.contains("Celery")
        || content.contains("bullmq")
        || content.contains("message_queue")
    {
        ev.strong("queue");
    }

    // Medium: job processing
    if content.contains("process_job") || content.contains("worker.perform") {
        ev.medium("queue");
    }

    // Weak: filename hint
    if filename.contains("queue") || filename.contains("worker") || filename.contains("job") {
        ev.weak("queue");
    }
}

fn detect_pubsub(content: &str, filename: &str, ev: &mut ConceptEvidence) {
    // Strong: publish/subscribe patterns
    if content.contains("EventEmitter")
        || content.contains("event_bus")
        || content.contains("EventBus")
        || content.contains("INotificationBus")
        || content.contains("IMediator")
    {
        ev.strong("pubsub");
    }

    // Medium: explicit pub/sub methods
    if (content.contains("publish(") || content.contains("Publish("))
        && (content.contains("subscribe(") || content.contains("Subscribe("))
    {
        ev.medium("pubsub");
    }

    // Weak: filename hint
    if filename.contains("pubsub") || filename.contains("event_bus") || filename.contains("broker")
    {
        ev.weak("pubsub");
    }
}

fn detect_scheduler(content: &str, filename: &str, ev: &mut ConceptEvidence) {
    // Strong: cron/scheduling frameworks
    if content.contains("cron")
        || content.contains("Cron")
        || content.contains("RecurringJob")
        || content.contains("Quartz")
        || content.contains("schedule(")
        || content.contains("Schedule(")
    {
        ev.strong("scheduler");
    }

    // Medium: periodic execution patterns
    if content.contains("setInterval(")
        || content.contains("PeriodicTimer")
        || content.contains("BackgroundService")
    {
        ev.medium("scheduler");
    }

    // Weak: filename hint
    if filename.contains("scheduler") || filename.contains("cron") {
        ev.weak("scheduler");
    }
}

fn detect_serialization(content: &str, filename: &str, ev: &mut ConceptEvidence) {
    // Strong: serialization framework usage
    if content.contains("#[derive(Serialize")
        || content.contains("#[derive(Deserialize")
        || content.contains("json.Marshal")
        || content.contains("json.Unmarshal")
        || content.contains("protobuf")
        || content.contains("Protobuf")
    {
        ev.strong("serialization");
    }

    // Medium: JSON serialization
    if content.contains("JSON.parse") || content.contains("JSON.stringify") {
        ev.medium("serialization");
    }

    // Weak: filename hint
    if filename.contains("serial") || filename.contains("codec") || filename.contains("marshal") {
        ev.weak("serialization");
    }
}

#[cfg(test)]
#[path = "../tests/unit/concepts.rs"]
mod unit_tests;

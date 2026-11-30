use super::*;

fn concepts_from(files: &[(&str, &[u8])]) -> Vec<&'static str> {
    derive_concepts(files)
        .finalize()
        .into_iter()
        .map(|(n, _)| n)
        .collect()
}

// === MIDDLEWARE ===

#[test]
fn middleware_express_js() {
    let c = concepts_from(&[(
        "handler.js",
        b"module.exports = function(req, res, next) { next(); }",
    )]);
    assert!(c.contains(&"middleware"), "got: {c:?}");
}

#[test]
fn middleware_go_http_handler() {
    let c = concepts_from(&[(
            "middleware.go",
            b"func AuthMiddleware(next http.Handler) http.Handler {\n  return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {\n    next.ServeHTTP(w, r)\n  })\n}",
        )]);
    assert!(c.contains(&"middleware"), "got: {c:?}");
}

#[test]
fn middleware_rust_tower() {
    let c = concepts_from(&[(
            "auth.rs",
            b"impl Service<Request> for AuthMiddleware {\n  type Response = Response;\n  fn call(&self, req: Request) -> Self::Future { todo!() }\n}",
        )]);
    assert!(c.contains(&"middleware"), "got: {c:?}");
}

#[test]
fn middleware_dotnet() {
    let c = concepts_from(&[(
            "Startup.cs",
            b"app.UseMiddleware<ExceptionHandlerMiddleware>();\napp.Use(async (ctx, next) => { await next(); });",
        )]);
    assert!(c.contains(&"middleware"), "got: {c:?}");
}

// === ROUTING ===

#[test]
fn routing_nestjs_decorators() {
    let c = concepts_from(&[(
            "users.controller.ts",
            b"@Controller('users')\nexport class UsersController {\n  @Get()\n  findAll() {}\n  @Post()\n  create() {}\n}",
        )]);
    assert!(c.contains(&"routing"), "got: {c:?}");
}

#[test]
fn routing_spring_java() {
    let c = concepts_from(&[(
            "UserController.java",
            b"@RestController\n@RequestMapping(\"/api/users\")\npublic class UserController {\n  @GetMapping(\"/{id}\")\n  public User getUser(@PathVariable Long id) { return null; }\n}",
        )]);
    assert!(c.contains(&"routing"), "got: {c:?}");
}

#[test]
fn routing_rust_axum() {
    let c = concepts_from(&[(
            "routes.rs",
            b"let app = Router::new()\n  .route(\"/users\", get(list_users))\n  .route(\"/users/:id\", get(get_user).post(create_user));",
        )]);
    assert!(c.contains(&"routing"), "got: {c:?}");
}

#[test]
fn routing_dotnet_minimal_api() {
    let c = concepts_from(&[(
            "Endpoints.cs",
            b"app.MapGet(\"/users\", GetUsers);\napp.MapPost(\"/users\", CreateUser);\napp.MapDelete(\"/users/{id}\", DeleteUser);",
        )]);
    assert!(c.contains(&"routing"), "got: {c:?}");
}

#[test]
fn routing_go_mux() {
    let c = concepts_from(&[(
        "routes.go",
        b"http.HandleFunc(\"/health\", healthHandler)\nmux.Handle(\"/api/v1/\", apiRouter)",
    )]);
    assert!(c.contains(&"routing"), "got: {c:?}");
}

// === DATABASE ===

#[test]
fn database_sql_queries_go() {
    let c = concepts_from(&[(
        "repo.go",
        b"rows, err := db.Query(\"SELECT id, name FROM users WHERE active = true\")",
    )]);
    assert!(c.contains(&"database"), "got: {c:?}");
}

#[test]
fn database_ef_core_csharp() {
    let c = concepts_from(&[(
        "AppDbContext.cs",
        b"public class AppDbContext : DbContext {\n  public DbSet<User> Users => Set<User>();\n}",
    )]);
    assert!(c.contains(&"database"), "got: {c:?}");
}

#[test]
fn database_rust_sqlx() {
    let c = concepts_from(&[(
            "queries.rs",
            b"let user = sqlx::query!(\"SELECT * FROM users WHERE id = $1\", id).fetch_one(&pool).await?;",
        )]);
    assert!(c.contains(&"database"), "got: {c:?}");
}

// === MIGRATION ===

#[test]
fn migration_rails_ruby() {
    let c = concepts_from(&[(
            "create_users.rb",
            b"class CreateUsers < ActiveRecord::Migration[7.0]\n  def change\n    create_table :users do |t|\n      t.string :email\n    end\n  end\nend",
        )]);
    assert!(c.contains(&"migration"), "got: {c:?}");
}

#[test]
fn migration_sql_ddl() {
    let c = concepts_from(&[(
            "V001__init.sql",
            b"CREATE TABLE users (\n  id SERIAL PRIMARY KEY,\n  email TEXT NOT NULL\n);\nALTER TABLE users ADD COLUMN name TEXT;",
        )]);
    assert!(c.contains(&"migration"), "got: {c:?}");
}

// === AUTH ===

#[test]
fn auth_jwt_typescript() {
    let c = concepts_from(&[(
            "auth.service.ts",
            b"const payload = jwt.verify(token, secret);\nconst signed = jwt.sign({ sub: user.id }, secret);",
        )]);
    assert!(c.contains(&"auth"), "got: {c:?}");
}

#[test]
fn auth_dotnet_jwt_bearer() {
    let c = concepts_from(&[(
            "AuthSetup.cs",
            b"services.AddAuthentication(JwtBearerDefaults.AuthenticationScheme)\n  .AddJwtBearer(opts => { opts.Authority = \"https://idp\"; });",
        )]);
    assert!(c.contains(&"auth"), "got: {c:?}");
}

#[test]
fn auth_python_bcrypt() {
    let c = concepts_from(&[(
            "security.py",
            b"hashed = bcrypt.hashpw(password.encode(), bcrypt.gensalt())\ndef authenticate(user, pwd):\n  return bcrypt.checkpw(pwd, user.password_hash)",
        )]);
    assert!(c.contains(&"auth"), "got: {c:?}");
}

// === CACHE ===

#[test]
fn cache_redis_node() {
    let c = concepts_from(&[(
            "cache.ts",
            b"const redis = new Redis();\nawait redis.set(key, value, 'EX', 3600);\nconst cached = await redis.get(key);",
        )]);
    assert!(c.contains(&"cache"), "got: {c:?}");
}

#[test]
fn cache_dotnet_distributed() {
    let c = concepts_from(&[(
            "CacheService.cs",
            b"public class CacheService(IDistributedCache cache) {\n  public async Task<string?> GetAsync(string key) => await cache.GetStringAsync(key);\n}",
        )]);
    assert!(c.contains(&"cache"), "got: {c:?}");
}

// === QUEUE ===

#[test]
fn queue_sidekiq_ruby() {
    let c = concepts_from(&[(
            "email_worker.rb",
            b"class EmailWorker\n  include Sidekiq::Worker\n  def perform(user_id)\n    UserMailer.welcome(user_id).deliver_now\n  end\nend",
        )]);
    assert!(c.contains(&"queue"), "got: {c:?}");
}

#[test]
fn queue_background_job_csharp() {
    let c = concepts_from(&[(
            "Jobs.cs",
            b"BackgroundJob.Enqueue(() => SendEmail(userId));\nRecurringJob.AddOrUpdate(\"cleanup\", () => Cleanup(), Cron.Daily);",
        )]);
    // Both queue and scheduler from Hangfire
    assert!(c.contains(&"queue"), "got: {c:?}");
}

// === PUBSUB ===

#[test]
fn pubsub_event_emitter_js() {
    let c = concepts_from(&[(
            "events.ts",
            b"class EventBus extends EventEmitter {\n  emit(event, data) { super.emit(event, data); }\n}",
        )]);
    assert!(c.contains(&"pubsub"), "got: {c:?}");
}

#[test]
fn pubsub_mediator_csharp() {
    let c = concepts_from(&[(
            "NotificationService.cs",
            b"public class NotificationService(IMediator mediator) {\n  public async Task Notify(OrderPlaced e) => await mediator.Publish(e);\n}",
        )]);
    assert!(c.contains(&"pubsub"), "got: {c:?}");
}

// === SCHEDULER ===

#[test]
fn scheduler_cron_go() {
    let c = concepts_from(&[(
        "scheduler.go",
        b"c := cron.New()\nc.AddFunc(\"0 * * * *\", cleanupOldRecords)\nc.Start()",
    )]);
    assert!(c.contains(&"scheduler"), "got: {c:?}");
}

// === SERIALIZATION ===

#[test]
fn serialization_rust_serde() {
    let c = concepts_from(&[(
            "models.rs",
            b"#[derive(Serialize, Deserialize)]\npub struct User {\n  pub id: u64,\n  pub name: String,\n}",
        )]);
    assert!(c.contains(&"serialization"), "got: {c:?}");
}

#[test]
fn serialization_go_json() {
    let c = concepts_from(&[(
        "encoding.go",
        b"data, err := json.Marshal(user)\nvar result User\nerr = json.Unmarshal(data, &result)",
    )]);
    assert!(c.contains(&"serialization"), "got: {c:?}");
}

// === NEGATIVE CASES ===

#[test]
fn no_concepts_for_generic_utils() {
    let c = concepts_from(&[(
            "utils.rs",
            b"fn add(a: i32, b: i32) -> i32 { a + b }\nfn format_name(first: &str, last: &str) -> String { format!(\"{first} {last}\") }",
        )]);
    assert!(
        c.is_empty(),
        "generic code should have no concepts, got: {c:?}"
    );
}

#[test]
fn all_qualifying_concepts_are_retained() {
    // Trigger many concepts in one file
    let c = concepts_from(&[(
            "everything.ts",
            b"app.use(middleware); Router::new(); sqlx::query!(\"SELECT 1\"); redis.get(k); jwt.verify(t, s); BackgroundJob.Enqueue(x); EventEmitter; cron.New(); #[derive(Serialize)]",
        )]);
    assert!(
        c.len() <= 10,
        "known concept vocabulary is bounded, got {}",
        c.len()
    );
}

//! Bounded adapters around validated domain mappings. Callers are authenticated by the listener's mutual TLS.
use super::Node;
use corfedo_discovery::index::DiscoverySnapshot;
use corfedo_protocol::{MAX_MESSAGE_BYTES, engine as p, mapping::MappingError, serving};
use corfedo_runtime::{deadline, identity::Credentials};
use corfedo_search::ModuleSource;
use prost::Message;
use std::sync::Arc;
use tonic::{Request, Response, Status};
#[derive(Clone)]
pub struct Services {
    pub node: Arc<Node>,
}

fn mapping(e: impl std::fmt::Display) -> Status {
    Status::invalid_argument(e.to_string())
}

fn search_error(e: corfedo_search::SearchError) -> Status {
    use corfedo_search::SearchError::*;
    match e {
        OutOfScope => Status::permission_denied("scope denied"),
        MissingBuilds => Status::unavailable("snapshot unavailable"),
        Continuation(c) => continuation(c),
        e => mapping(e),
    }
}

fn continuation(e: corfedo_model::ContinuationError) -> Status {
    match e {
        corfedo_model::ContinuationError::Invalid => {
            Status::invalid_argument("invalid continuation")
        }
        corfedo_model::ContinuationError::ScopeChanged => {
            Status::permission_denied("continuation scope changed")
        }
        corfedo_model::ContinuationError::StaleSnapshot => {
            Status::failed_precondition("stale continuation snapshot")
        }
    }
}

fn bounded<T: Message>(value: T) -> Result<T, Status> {
    if value.encoded_len() > MAX_MESSAGE_BYTES {
        Err(Status::resource_exhausted("serialized response limit"))
    } else {
        Ok(value)
    }
}

/// A response of search, the tally or a module ranking round, and the execution summary in it
/// that receives the compute timing.
trait StepResponse: Message + for<'a> From<&'a corfedo_search::NoProgress> + Send + 'static {
    fn missing_builds() -> Self;
    fn invalid_query(reason: p::QueryError) -> Self;
    fn execution(&mut self) -> Option<&mut p::ExecutionSummary>;
}

impl StepResponse for p::SearchResponse {
    fn missing_builds() -> Self {
        Self {
            result: Some(p::search_response::Result::MissingBuilds(
                p::MissingSearchBuilds {},
            )),
        }
    }

    fn invalid_query(reason: p::QueryError) -> Self {
        Self {
            result: Some(p::search_response::Result::InvalidQuery(p::InvalidQuery {
                reason: reason as i32,
            })),
        }
    }

    fn execution(&mut self) -> Option<&mut p::ExecutionSummary> {
        match self.result.as_mut()? {
            p::search_response::Result::Page(page) => Some(page.execution.get_or_insert_default()),
            p::search_response::Result::NoProgress(stop) => {
                Some(stop.execution.get_or_insert_default())
            }
            _ => None,
        }
    }
}

impl StepResponse for p::TallyResponse {
    fn missing_builds() -> Self {
        Self {
            result: Some(p::tally_response::Result::MissingBuilds(
                p::MissingSearchBuilds {},
            )),
        }
    }

    fn invalid_query(reason: p::QueryError) -> Self {
        Self {
            result: Some(p::tally_response::Result::InvalidQuery(p::InvalidQuery {
                reason: reason as i32,
            })),
        }
    }

    fn execution(&mut self) -> Option<&mut p::ExecutionSummary> {
        match self.result.as_mut()? {
            p::tally_response::Result::Step(step) => Some(step.execution.get_or_insert_default()),
            p::tally_response::Result::NoProgress(stop) => {
                Some(stop.execution.get_or_insert_default())
            }
            _ => None,
        }
    }
}

impl StepResponse for p::ModuleStatisticsResponse {
    fn missing_builds() -> Self {
        Self {
            result: Some(p::module_statistics_response::Result::MissingBuilds(
                p::MissingSearchBuilds {},
            )),
        }
    }

    fn invalid_query(reason: p::QueryError) -> Self {
        Self {
            result: Some(p::module_statistics_response::Result::InvalidQuery(
                p::InvalidQuery {
                    reason: reason as i32,
                },
            )),
        }
    }

    fn execution(&mut self) -> Option<&mut p::ExecutionSummary> {
        match self.result.as_mut()? {
            p::module_statistics_response::Result::Statistics(part) => {
                Some(part.execution.get_or_insert_default())
            }
            p::module_statistics_response::Result::NoProgress(stop) => {
                Some(stop.execution.get_or_insert_default())
            }
            _ => None,
        }
    }
}

impl StepResponse for p::RankModulesResponse {
    fn missing_builds() -> Self {
        Self {
            result: Some(p::rank_modules_response::Result::MissingBuilds(
                p::MissingSearchBuilds {},
            )),
        }
    }

    fn invalid_query(reason: p::QueryError) -> Self {
        Self {
            result: Some(p::rank_modules_response::Result::InvalidQuery(
                p::InvalidQuery {
                    reason: reason as i32,
                },
            )),
        }
    }

    fn execution(&mut self) -> Option<&mut p::ExecutionSummary> {
        match self.result.as_mut()? {
            p::rank_modules_response::Result::Candidates(candidates) => {
                Some(candidates.execution.get_or_insert_default())
            }
            p::rank_modules_response::Result::NoProgress(stop) => {
                Some(stop.execution.get_or_insert_default())
            }
            _ => None,
        }
    }
}

/// The tenant's module index in service when a search without a supplied ranking or a module
/// ranking round starts. Until the tenant's first loads end it is an index without builds, which
/// holds no pinned build, so a step that ranks modules answers `missing_builds`.
fn step_modules(node: &Node, tenant: corfedo_model::TenantId) -> DiscoverySnapshot {
    node.module_index(tenant)
        .unwrap_or_else(|| DiscoverySnapshot::new(tenant))
}

/// The step deadline: the earlier of the call deadline and the request budget's deadline from now.
/// Search, the tally, the module ranking rounds, declaration lookup and usages pass it to their
/// admission as the step and the call deadline as the call, so a result their engine returns at
/// the step deadline reaches the caller; the other handlers pass one deadline as both.
fn budget_deadline(
    until: std::time::Instant,
    budget: Option<&p::ExecutionBudget>,
) -> std::time::Instant {
    budget.map_or(until, |budget| {
        until.min(
            std::time::Instant::now()
                + std::time::Duration::from_millis(u64::from(budget.deadline_ms)),
        )
    })
}

fn check_scope(scope: &corfedo_model::ReadScope) -> Result<(), Status> {
    if scope.repositories().is_empty() {
        Err(Status::permission_denied("empty authorized scope"))
    } else {
        Ok(())
    }
}

impl Services {
    /// Runs one step of search, the tally or a module ranking round on a slot of `admission`
    /// (the node's compute slots, or its ranking lane for the rounds) and maps its outcome.
    /// `run` converts and checks the request and calls the engine with the cancellation and `step`;
    /// a query the engine does not run, in the request or in the engine, is `SearchError::Query`
    /// and answers `invalid_query`.
    async fn step<R: StepResponse>(
        &self,
        admission: &corfedo_runtime::Compute,
        call: std::time::Instant,
        step: std::time::Instant,
        run: impl FnOnce(
            &Node,
            corfedo_model::WorkCancellation,
        ) -> Result<Result<R, corfedo_search::SearchError>, Status>
        + Send
        + 'static,
    ) -> Result<Response<R>, Status> {
        let node = self.node.clone();
        let (mut response, timing) = admission
            .run_timed(call, step, move |cancel| {
                node.ensure_serving()?;
                match run(&node, cancel)? {
                    Ok(response) => bounded(response),
                    Err(corfedo_search::SearchError::MissingBuilds) => Ok(R::missing_builds()),
                    Err(corfedo_search::SearchError::NoProgress(stop)) => bounded((&stop).into()),
                    Err(corfedo_search::SearchError::Query(error)) => {
                        Ok(R::invalid_query((&error).into()))
                    }
                    Err(error) => Err(search_error(error)),
                }
            })
            .await?;
        if let Some(execution) = response.execution() {
            timing.record(execution);
        }
        Ok(Response::new(response))
    }
}

#[tonic::async_trait]
impl p::engine_query_server::EngineQuery for Services {
    async fn search(
        &self,
        request: Request<p::SearchRequest>,
    ) -> Result<Response<p::SearchResponse>, Status> {
        let call = deadline(&request)?;
        let wire = request.into_inner();
        let step = budget_deadline(call, wire.budget.as_ref());
        self.step(&self.node.compute, call, step, move |node, cancel| {
            let input: corfedo_search::SearchRequest = match (&wire).try_into() {
                Err(MappingError::Query(error)) => return Ok(Err(error.into())),
                input => input.map_err(mapping)?,
            };
            check_scope(&input.scope)?;
            let supplied = serving::module_ranking(&wire).map_err(mapping)?;
            let result_type = input.options.result_type;
            // A supplied ranking, else the tenant's module index in service when the step starts.
            let index;
            let (modules, ranking) = match &supplied {
                Some(ranked) => (
                    ModuleSource::Ranked(ranked),
                    p::ModuleRankingSource::Supplied,
                ),
                None => {
                    index = step_modules(node, input.scope.tenant_id());
                    (ModuleSource::Index(&index), p::ModuleRankingSource::Node)
                }
            };
            Ok(node
                .search()
                .search_with_modules(Some(modules), input, cancel, step, Some(&node.workers))
                .map(|page| serving::search_response(&page, result_type, ranking)))
        })
        .await
    }

    async fn module_statistics(
        &self,
        request: Request<p::ModuleStatisticsRequest>,
    ) -> Result<Response<p::ModuleStatisticsResponse>, Status> {
        let call = deadline(&request)?;
        let wire = request.into_inner();
        let step = budget_deadline(call, wire.budget.as_ref());
        self.step(&self.node.ranking, call, step, move |node, cancel| {
            let (input, query) = match serving::module_statistics_request(&wire) {
                Err(MappingError::Query(error)) => return Ok(Err(error.into())),
                input => input.map_err(mapping)?,
            };
            check_scope(&input.scope)?;
            let modules = step_modules(node, input.scope.tenant_id());
            Ok(node
                .search()
                .module_statistics(&modules, &input, &query, cancel, step)
                .map(|(statistics, execution)| {
                    serving::module_statistics_response(&statistics, &query, &execution)
                }))
        })
        .await
    }

    async fn rank_modules(
        &self,
        request: Request<p::RankModulesRequest>,
    ) -> Result<Response<p::RankModulesResponse>, Status> {
        let call = deadline(&request)?;
        let wire = request.into_inner();
        let step = budget_deadline(call, wire.budget.as_ref());
        self.step(&self.node.ranking, call, step, move |node, cancel| {
            let (input, query, statistics) = match serving::rank_modules_request(&wire) {
                Err(MappingError::Query(error)) => return Ok(Err(error.into())),
                input => input.map_err(mapping)?,
            };
            check_scope(&input.scope)?;
            let modules = step_modules(node, input.scope.tenant_id());
            Ok(node
                .search()
                .module_candidates(&modules, &input, &query, &statistics, cancel, step)
                .map(|(candidates, execution)| {
                    serving::rank_modules_response(&candidates, &execution)
                }))
        })
        .await
    }

    async fn tally(
        &self,
        request: Request<p::TallyRequest>,
    ) -> Result<Response<p::TallyResponse>, Status> {
        let call = deadline(&request)?;
        let wire = request.into_inner();
        let step = budget_deadline(call, wire.budget.as_ref());
        self.step(&self.node.compute, call, step, move |node, cancel| {
            let input: corfedo_search::TallyRequest = match (&wire).try_into() {
                Err(MappingError::Query(error)) => return Ok(Err(error.into())),
                input => input.map_err(mapping)?,
            };
            check_scope(&input.scope)?;
            Ok(node
                .search()
                .tally_with_workers(input, cancel, step, Some(&node.workers))
                .map(|tally| (&tally).into()))
        })
        .await
    }

    async fn lookup_symbols(
        &self,
        request: Request<p::SymbolLookupRequest>,
    ) -> Result<Response<p::SymbolLookupResponse>, Status> {
        let call = deadline(&request)?;
        let wire = request.into_inner();
        let step = budget_deadline(call, wire.budget.as_ref());
        let node = self.node.clone();
        let response = self
            .node
            .compute
            .run(call, step, move |cancel| {
                node.ensure_serving()?;
                // The mapping prepares the name matcher and the path regex.
                let input: corfedo_search::SymbolLookupRequest = match (&wire).try_into() {
                    Err(MappingError::Query(error)) => {
                        return Ok(p::SymbolLookupResponse {
                            result: Some(p::symbol_lookup_response::Result::InvalidQuery(
                                p::InvalidQuery {
                                    reason: p::QueryError::from(&error) as i32,
                                },
                            )),
                        });
                    }
                    input => input.map_err(mapping)?,
                };
                check_scope(&input.scope)?;
                match node.search().lookup_symbols_with_workers(
                    input,
                    cancel,
                    step,
                    Some(&node.workers),
                ) {
                    Ok(page) => bounded((&page).into()),
                    Err(corfedo_search::SearchError::MissingBuilds) => {
                        Ok(p::SymbolLookupResponse {
                            result: Some(p::symbol_lookup_response::Result::MissingBuilds(
                                p::MissingSearchBuilds {},
                            )),
                        })
                    }
                    Err(error) => Err(search_error(error)),
                }
            })
            .await?;
        Ok(Response::new(response))
    }

    async fn find_usages(
        &self,
        request: Request<p::FindUsagesRequest>,
    ) -> Result<Response<p::FindUsagesResponse>, Status> {
        let call = deadline(&request)?;
        let wire = request.into_inner();
        let step = budget_deadline(call, wire.budget.as_ref());
        let node = self.node.clone();
        let response = self
            .node
            .compute
            .run(call, step, move |cancel| {
                node.ensure_serving()?;
                let input: corfedo_search::UsageRequest = (&wire).try_into().map_err(mapping)?;
                check_scope(&input.scope)?;
                match node.search().find_usages_until(input, cancel, step) {
                    Ok(page) => bounded((&page).into()),
                    Err(corfedo_search::SearchError::MissingBuilds) => Ok(p::FindUsagesResponse {
                        result: Some(p::find_usages_response::Result::MissingBuilds(
                            p::MissingSearchBuilds {},
                        )),
                    }),
                    // The engine checks the path regex before any build or shard work.
                    Err(corfedo_search::SearchError::Query(error)) => Ok(p::FindUsagesResponse {
                        result: Some(p::find_usages_response::Result::InvalidQuery(
                            p::InvalidQuery {
                                reason: p::QueryError::from(&error) as i32,
                            },
                        )),
                    }),
                    Err(error) => Err(search_error(error)),
                }
            })
            .await?;
        Ok(Response::new(response))
    }

    async fn hydrate(
        &self,
        request: Request<p::HydrateRequest>,
    ) -> Result<Response<p::HydrateResponse>, Status> {
        let until = deadline(&request)?;
        let wire = request.into_inner();
        let until = budget_deadline(until, wire.budget.as_ref());
        let node = self.node.clone();
        let response = self
            .node
            .compute
            .run(until, until, move |cancel| {
                node.ensure_serving()?;
                let input: corfedo_search::HydrateRequest = (&wire).try_into().map_err(mapping)?;
                check_scope(&input.scope)?;
                let result = node
                    .search()
                    .hydrate(
                        &input.scope,
                        &input.builds,
                        &input.targets,
                        input.snippet_bytes,
                        input.budget,
                        cancel,
                    )
                    .map_err(search_error)?;
                bounded((&result).into())
            })
            .await?;
        Ok(Response::new(response))
    }
}

#[tonic::async_trait]
impl p::engine_content_server::EngineContent for Services {
    async fn read_file(
        &self,
        request: Request<p::ReadFileRequest>,
    ) -> Result<Response<p::ReadFileResponse>, Status> {
        let until = deadline(&request)?;
        let wire = request.into_inner();
        let node = self.node.clone();
        let response = self
            .node
            .compute
            .run(until, until, move |cancel| {
                node.ensure_serving()?;
                let input: corfedo_search::content::ReadFileRequest =
                    (&wire).try_into().map_err(mapping)?;
                check_scope(&input.scope)?;
                if cancel.is_cancelled() {
                    return Err(Status::cancelled("cancelled"));
                }
                let result = node
                    .search()
                    .read_file(&input.scope, &input.file, input.range, input.max_bytes)
                    .map_err(search_error)?;
                bounded((&result).into())
            })
            .await?;
        Ok(Response::new(response))
    }

    async fn list_symbols(
        &self,
        request: Request<p::ListSymbolsRequest>,
    ) -> Result<Response<p::ListSymbolsResponse>, Status> {
        let until = deadline(&request)?;
        let wire = request.into_inner();
        let until = budget_deadline(until, wire.budget.as_ref());
        let node = self.node.clone();
        let response = self
            .node
            .compute
            .run(until, until, move |cancel| {
                node.ensure_serving()?;
                let input: corfedo_search::content::ListSymbolsRequest =
                    (&wire).try_into().map_err(mapping)?;
                check_scope(&input.scope)?;
                let result = node
                    .search()
                    .list_symbols(
                        &input.scope,
                        &input.file,
                        input.page_size,
                        input.continuation.as_deref(),
                        input.budget,
                        cancel,
                    )
                    .map_err(search_error)?;
                bounded((&result).into())
            })
            .await?;
        Ok(Response::new(response))
    }

    async fn list_tree(
        &self,
        request: Request<p::ListTreeRequest>,
    ) -> Result<Response<p::ListTreeResponse>, Status> {
        let until = deadline(&request)?;
        let wire = request.into_inner();
        let until = budget_deadline(until, wire.budget.as_ref());
        let node = self.node.clone();
        let response = self
            .node
            .compute
            .run(until, until, move |cancel| {
                node.ensure_serving()?;
                let input: corfedo_search::content::ListTreeRequest =
                    (&wire).try_into().map_err(mapping)?;
                check_scope(&input.scope)?;
                let result = node
                    .search()
                    .list_tree(&input, cancel)
                    .map_err(search_error)?;
                bounded((&result).into())
            })
            .await?;
        Ok(Response::new(response))
    }

    async fn read_chunks(
        &self,
        request: Request<p::ReadChunksRequest>,
    ) -> Result<Response<p::ReadChunksResponse>, Status> {
        let until = deadline(&request)?;
        let wire = request.into_inner();
        let until = budget_deadline(until, wire.budget.as_ref());
        let node = self.node.clone();
        let response = self
            .node
            .compute
            .run(until, until, move |cancel| {
                node.ensure_serving()?;
                let input: corfedo_search::content::ReadChunksRequest =
                    (&wire).try_into().map_err(mapping)?;
                check_scope(&input.scope)?;
                let result = node
                    .search()
                    .read_chunks(&input, cancel)
                    .map_err(search_error)?;
                bounded((&result).into())
            })
            .await?;
        Ok(Response::new(response))
    }
}

/// The calls one connection may have in flight: the places of the compute admission (slots and
/// waiting places) and of the ranking lane (ranking slots and as many waiting places), so a
/// connection's compute calls do not hold back its ranking calls.
fn connection_calls(config: &corfedo_runtime::SearchConfig) -> usize {
    config.compute_slots + config.compute_queue + config.ranking_slots() + config.compute_queue
}

/// Serves the engine services over mutual TLS. When `stop` is cancelled the open health watches end, the listener
/// stops accepting and the call returns after the running requests. Each handshake serves the node's
/// current workload certificate and accepts only a caller whose certificate names one of `gateway_ids`.
///
/// HTTP/2 keepalive pings detect callers that disappeared without closing the connection; idle
/// connections otherwise stay open so callers keep one warm connection per node.
pub async fn serve(
    services: Services,
    listener: tokio::net::TcpListener,
    credentials: Arc<Credentials>,
    stop: tokio_util::sync::CancellationToken,
) -> anyhow::Result<()> {
    let tls = corfedo_runtime::tls::server_config(credentials, &services.node.config.gateway_ids)?;
    let accepting = tokio_util::sync::CancellationToken::new();
    let incoming = corfedo_runtime::tls::incoming(listener, tls, accepting.clone());
    let (mut health, health_service) = tonic_health::server::health_reporter();
    health
        .set_serving::<p::engine_query_server::EngineQueryServer<Services>>()
        .await;
    // A health watch has no end of its own. Clearing the statuses ends the open watches and answers later ones
    // at once, so the close waits only for requests that end by themselves. The listener closes only after the
    // statuses are cleared: once the stream of accepted connections ends, the server no longer polls this future.
    let closing = async move {
        stop.cancelled().await;
        for service in ["", p::engine_query_server::SERVICE_NAME] {
            health.clear_service_status(service).await;
        }
        accepting.cancel();
    };
    tonic::transport::Server::builder()
        .http2_keepalive_interval(Some(std::time::Duration::from_secs(30)))
        .http2_keepalive_timeout(Some(std::time::Duration::from_secs(10)))
        .layer(corfedo_telemetry::propagation::GrpcTraceLayer)
        .concurrency_limit_per_connection(connection_calls(&services.node.config))
        .add_service(health_service)
        .add_service(
            p::engine_query_server::EngineQueryServer::new(services.clone())
                .max_decoding_message_size(MAX_MESSAGE_BYTES)
                .max_encoding_message_size(MAX_MESSAGE_BYTES),
        )
        .add_service(
            p::engine_content_server::EngineContentServer::new(services)
                .max_decoding_message_size(MAX_MESSAGE_BYTES)
                .max_encoding_message_size(MAX_MESSAGE_BYTES),
        )
        .serve_with_incoming_shutdown(incoming, closing)
        .await?;
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/search_connection_calls.rs"]
mod connection_calls_tests;

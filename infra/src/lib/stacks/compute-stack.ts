import * as cdk from 'aws-cdk-lib';
import * as iam from 'aws-cdk-lib/aws-iam';
import * as lambda from 'aws-cdk-lib/aws-lambda';
import * as lambdaEventSources from 'aws-cdk-lib/aws-lambda-event-sources';
import * as logs from 'aws-cdk-lib/aws-logs';
import * as s3 from 'aws-cdk-lib/aws-s3';
import * as sns from 'aws-cdk-lib/aws-sns';
import * as snsSubscriptions from 'aws-cdk-lib/aws-sns-subscriptions';
import * as sqs from 'aws-cdk-lib/aws-sqs';
import * as ssm from 'aws-cdk-lib/aws-ssm';
import type { Construct } from 'constructs';

import type { EnvironmentConfig } from '../types.js';
import {
  createBoxMetricsUser,
  publishIngestMetrics,
} from '../ingest-metrics.js';
import {
  PRICES_LAMBDA_LOG_REMOVAL_POLICY,
  PRICES_LAMBDA_LOG_RETENTION,
  createPricesLambdaRole,
  lambdaLogGroupName,
  pricesLambdaDefaults,
} from '../lambda-baseline.js';
import {
  hubTokenSecretName,
  mtlsSecretArnFromParts,
  mtlsSecretName,
  portalOauthSecretName,
  secretsManagerLayerArn,
  x402ApiKeySecretName,
} from '../mtls.js';
import { createRollbackSchedule } from '../rollback-schedule.js';

const DLQ_RETENTION_DAYS = 14;

/**
 * Deterministic physical names for the live ledger-processor Lambda and its SQS
 * doorbell queue + DLQ. ComputeStack owns these resources; ObservabilityStack
 * imports these helpers to build CloudWatch alarm metric dimensions by name —
 * so the two stacks share a single source of truth with no cross-stack CFN
 * reference (mirrors `opsAlarmsTopicName`). A rename here now flows to the alarms
 * automatically instead of silently pointing them at a non-existent metric.
 */
export function ledgerProcessorFunctionName(envName: string): string {
  return `prices-${envName}-ledger-processor`;
}
export function ingestQueueName(envName: string): string {
  return `prices-ingest-${envName}`;
}
export function ingestDlqName(envName: string): string {
  return `prices-ingest-dlq-${envName}`;
}

/**
 * Cargo-lambda build output for the `prices-ledger-processor` binary.
 *
 * BE defines the equivalent Lambda with `cargo-lambda-cdk`'s
 * `RustFunction`, which shells out to `cargo lambda build` at synth.
 * The prices-api infra does not (yet) carry that dependency, so this
 * stack consumes the pre-built `provided.al2023` bootstrap via
 * `Code.fromAsset`. `make deploy-production-compute` builds it first, via
 * `make build-lambdas` (`tools/scripts/build-lambda-assets.sh`, task 0141);
 * a raw `cdk deploy` does not, and packages whatever is on disk:
 *
 *     cargo lambda build -p prices-ledger-processor --release --arm64 --features lambda
 *
 * `--features lambda` is REQUIRED: the `prices-ledger-processor` bin is
 * `required-features = ["lambda"]`, so a build without it silently skips
 * the bin and produces no bootstrap — CDK would then package a stale
 * asset. Writes `target/lambda/prices-ledger-processor/bootstrap`.
 * Production follow-up: add `cargo-lambda-cdk` and swap this for
 * `RustFunction` so synth builds the binary (mirrors BE exactly).
 * Override with `LEDGER_PROCESSOR_ASSET_DIR` if needed.
 */
const LEDGER_PROCESSOR_ASSET_DIR =
  process.env['LEDGER_PROCESSOR_ASSET_DIR'] ??
  '../target/lambda/prices-ledger-processor';

/**
 * Cargo-lambda build output for the `prices-api` binary (the single axum
 * api-handler, ADR 0008). Build it first:
 *
 *     cargo lambda build -p prices-api --release --arm64 --features lambda
 *
 * which writes `target/lambda/prices-api/bootstrap`. Same pre-built-asset
 * convention as the ledger processor (RustFunction adoption is a shared
 * follow-up). Override with `API_HANDLER_ASSET_DIR`.
 */
const API_HANDLER_ASSET_DIR =
  process.env['API_HANDLER_ASSET_DIR'] ?? '../target/lambda/prices-api';

/**
 * SSM keys the BE team publishes under the platform namespace and the
 * prices-api CDK reads **at deploy time** (NOT at Lambda runtime — the
 * Lambda only ever sees env vars; SSM is the deploy handshake). See
 * task 0038 spec §C.2.
 *
 * `ledgerEventsTopicArn` is the artefact of the 2026-06-10 SNS
 * decision (§C.1): BE moves the bucket notification to an SNS topic
 * and publishes its ARN here for prices-api to subscribe to. Topic
 * ownership + the cross-team handshake is tracked by task 0050.
 *
 * Only the bucket and the topic are read here; they go with the Lambda's
 * S3 path (task 0367, Step 3b). `ch-domain` and the network passphrase
 * come from our own `/prices/{env}/*` (Step 3a), below.
 */
function platformSsmKeys(envName: string) {
  const base = `/platform/${envName}`;
  return {
    ledgerBucketName: `${base}/stellar-ledger-data-bucket-name`,
    ledgerBucketArn: `${base}/stellar-ledger-data-bucket-arn`,
    ledgerEventsTopicArn: `${base}/ledger-events-topic-arn`,
  };
}

export interface ComputeStackProps extends cdk.StackProps {
  readonly config: EnvironmentConfig;
}

/**
 * Compute layer for prices-api.
 *
 * Owns the per-Lambda IAM roles + LogGroups for the two anchor
 * Lambdas, plus the full wiring of the live **Prices Ledger Processor**
 * Lambda (task 0038): its SQS doorbell queue + DLQ, the SNS fan-out
 * subscription, the Function itself, and the event-source-mapping.
 *
 * - `ledgerProcessorRole` / `ledgerProcessorLogGroup` +
 *   `ledgerProcessorFunction` — task 0038 (live S3-event-driven
 *   ingest). Role + queue + function are deliberately co-located in
 *   one stack: the event-source-mapping and the queue/bucket grants
 *   mutate the role's policy, so splitting them across stacks creates
 *   a CloudFormation dependency cycle. (BE keeps the same shape in a
 *   single `compute-stack.ts`.)
 * - `apiHandlerRole` / `apiHandlerLogGroup` — consumed by task 0040
 *   (axum REST handlers behind API Gateway); no Function yet.
 *
 * The four periodic-worker roles (task 0039) and the backfill-status
 * role (task 0055) are NOT pre-created here — those Lambdas are
 * coupled to the EventBridge Scheduler rules (0039) and API Gateway
 * routes (0055) defined alongside them; each calls
 * `createPricesLambdaRole` from `lib/lambda-baseline.ts`.
 *
 * Ingest topology (2026-06-10 cross-team decision, spec §C.1 — SNS
 * fan-out):
 *
 *     ledger PutObject → S3 ObjectCreated (BE's stellar-ledger-data)
 *                      → SNS topic (BE-owned)
 *                      ├─ SQS  ledger-ingest-{env}   (BE indexer)
 *                      └─ SQS  prices-ingest-{env}   (this stack) + DLQ
 *                                                    → ledger-processor Lambda
 *
 * prices-api owns its **own** queue + DLQ subscribed to BE's topic, so
 * a prices-side backlog never pressures BE's indexer queue (failure
 * isolation). BE and prices share one AWS account, so the SNS→SQS
 * subscription is same-account — no cross-account topic policy is
 * required, only the queue resource policy `SqsSubscription` adds.
 *
 * Mirrors BE's `compute-stack.ts`: `reservedConcurrentExecutions = 1`
 * and `batchSize = 1` are load-bearing for ordering (the doorbell-
 * cursor reconcile loop races the cursor under concurrency), not perf
 * knobs; `maxReceiveCount = 10` absorbs the ESM over-poll/throttle
 * churn that concurrency=1 induces; `visibilityTimeout = timeout + 60s`
 * so SQS never redelivers a doorbell still being processed.
 *
 * No VPC (ADR 0007 §3.6); identity to the Hetzner Caddy/CH endpoint is
 * mTLS, the bundle sourced via the Parameters and Secrets extension
 * layer. Deploy is gated on BE 0227 + task 0047 + BE publishing the
 * platform SSM keys; this ingest wiring is authored prepare-only.
 */
export class ComputeStack extends cdk.Stack {
  public readonly ledgerProcessorRole: iam.Role;
  public readonly ledgerProcessorLogGroup: logs.LogGroup;
  public readonly ledgerProcessorFunction: lambda.Function;
  public readonly ingestQueue: sqs.Queue;
  public readonly ingestDlq: sqs.Queue;
  public readonly apiHandlerRole: iam.Role;
  public readonly apiHandlerLogGroup: logs.LogGroup;
  /**
   * The single axum api-handler Lambda (ADR 0008). Consumed by
   * `ApiGatewayStack` as the proxy integration for all `/v1` routes.
   */
  public readonly apiHandlerFunction: lambda.Function;
  /**
   * `MTLS_SECRET_NAME` the ledger-processor (writer) Lambda reads — the
   * single `{cert,key,ca}` bundle for CH user `prices_writer`. Set on the
   * Function env below; the role is granted read on exactly this secret.
   */
  public readonly ledgerProcessorMtlsSecretName: string;
  /**
   * `MTLS_SECRET_NAME` the api-handler (reader) Lambda must read — the
   * single bundle for CH user `prices_reader`. Set on the Function env in
   * task 0040; the role is already granted read on exactly this secret.
   */
  public readonly apiHandlerMtlsSecretName: string;
  /**
   * `PORTAL_OAUTH_SECRET_NAME` the api-handler reads for portal sign-in
   * (task 0186) — the Discord client id/secret, the registered redirect URI and
   * the session signing key, as one JSON bundle. Set on the Function env below;
   * the role is granted read on exactly this secret and nothing else. The
   * secret's VALUE never appears in this template, in an env var, or in a log.
   */
  public readonly portalOauthSecretName: string;
  /**
   * `PORTAL_HUB_SECRET_NAME` the api-handler reads for the API hub's
   * dashboard contract (task 0348) — the key the hub's tokens are signed
   * with, `{"current", "previous"?}`. Set on the Function env below; the role
   * is granted read on exactly this secret (`PortalReadHubTokenSecret`). Not
   * under `prices/`: the hub's backend reads the same secret (see
   * `hubTokenSecretName`). Operator-created; the value never appears here.
   */
  public readonly portalHubSecretName: string;
  /**
   * `PORTAL_FREE_PLAN_PARAM` the api-handler reads for self-service key
   * issuance (task 0187) — the NAME of the SSM parameter holding the
   * `pricing-api-free` usage-plan id, not the id itself.
   *
   * It cannot be the id, and it cannot be a cross-stack reference: the plan is
   * created by `ApiGatewayStack`, which depends on this stack, so importing it
   * here would close a Compute -> Gateway -> Compute cycle — the same shape of
   * problem `apiBaseUrl` has. And it must not be hard-coded, because AWS
   * generates the id and it changes if the plan is ever replaced. So the
   * handler reads it on the first portal request per execution environment
   * (task 0311) through the Parameters and Secrets extension already attached
   * below, exactly as it reads secret VALUES by NAME.
   *
   * Two siblings since task 0311, set beside it on the Function env and for
   * the same reason: `PORTAL_API_ID_PARAM`, the NAME of the parameter holding
   * the REST API id (`/prices/{env}/api-gateway-id`, also published by
   * `ApiGatewayStack`), and `PORTAL_API_STAGE`, the stage name — a plain
   * literal, because the stage name IS `envName`. With both the backend keeps
   * only the usage plans on OUR API stage when it asks which plan a key is on.
   */
  public readonly portalFreePlanParameterName: string;

  constructor(scope: Construct, id: string, props: ComputeStackProps) {
    super(scope, id, props);

    const { config } = props;
    const { envName, awsRegion } = config;
    const lp = config.ledgerProcessor;
    const accountId = cdk.Stack.of(this).account;
    const keys = platformSsmKeys(envName);

    // Two mTLS identities, mirroring BE's per-service split: the ledger
    // processor writes as `prices_writer` (ingestion bundle); the api handler
    // reads as `prices_reader` (api bundle). Each role is granted read on ONLY
    // its own secret (least privilege). The secrets are created out-of-band by
    // the operator (see SecretsStack); CDK only names + grants + sets the env.
    this.ledgerProcessorMtlsSecretName = mtlsSecretName(envName, 'ingestion');
    this.apiHandlerMtlsSecretName = mtlsSecretName(envName, 'api');
    // Same pattern, third secret: the name is computed by the shared helper, the
    // grant is on that name's wildcard ARN, and the operator owns the value
    // (task 0186). Only the api-handler reads it — no worker signs a cookie.
    this.portalOauthSecretName = portalOauthSecretName(envName);
    // Fourth, the hub's (task 0348): named by the shared helper too, but the
    // name is the hub's spec's, since its backend reads the same secret.
    this.portalHubSecretName = hubTokenSecretName(envName);
    // Must match `ApiGatewayStack`'s `PricingApiFreePlanIdParam` exactly — the
    // two are the write and the read of one value, in two stacks that cannot
    // reference each other. Task 0194 audits the pair.
    this.portalFreePlanParameterName = `/prices/${envName}/pricing-api-free-plan-id`;

    // ---------------------------------------------------------------
    // Ledger Processor: baseline role + log group
    // ---------------------------------------------------------------
    this.ledgerProcessorRole = createPricesLambdaRole(
      this,
      'LedgerProcessorRole',
      {
        config,
        accountId,
        mtlsSecretName: this.ledgerProcessorMtlsSecretName,
      },
    );
    this.ledgerProcessorLogGroup = new logs.LogGroup(
      this,
      'LedgerProcessorLogGroup',
      {
        logGroupName: lambdaLogGroupName(envName, 'ledger-processor'),
        retention: PRICES_LAMBDA_LOG_RETENTION,
        removalPolicy: PRICES_LAMBDA_LOG_REMOVAL_POLICY,
      },
    );

    // ---------------------------------------------------------------
    // Deploy-time SSM reads (BE-published platform identifiers).
    // valueForStringParameter resolves via a CFN parameter at deploy;
    // the Lambda only ever sees the resulting env-var values.
    // ---------------------------------------------------------------
    const ledgerBucketName = ssm.StringParameter.valueForStringParameter(
      this,
      keys.ledgerBucketName,
    );
    const ledgerBucketArn = ssm.StringParameter.valueForStringParameter(
      this,
      keys.ledgerBucketArn,
    );
    const ledgerEventsTopicArn = ssm.StringParameter.valueForStringParameter(
      this,
      keys.ledgerEventsTopicArn,
    );
    // Bootstrap ledger for the doorbell cursor (`INITIAL_CURSOR`). The
    // reconcile loop's `/tmp` cursor file is empty on a fresh container, so
    // without a seed `cursor.read()` errors and every doorbell DLQs — the
    // Lambda can never start. Sourced from the prices-owned SSM namespace
    // (the operator seeds "live ingestion starts here" at deploy prep, like
    // the mTLS secrets) rather than committed config, so it is never a
    // stale magic number. One-time bootstrap; superseded by the durable
    // CH-backed cursor (task 0064).
    const initialCursor = ssm.StringParameter.valueForStringParameter(
      this,
      `/prices/${envName}/ledger-processor/initial-cursor`,
    );
    // ClickHouse host and network passphrase, seeded by the operator like
    // `initial-cursor` (infra/README.md §5). Read from our namespace, not the
    // explorer's `/platform/{env}/*`, which it retires with its AWS ingestion
    // (task 0367, Step 3a). EventBridge reads the same `ch-domain`.
    const chDomain = ssm.StringParameter.valueForStringParameter(
      this,
      `/prices/${envName}/ch-domain`,
    );
    const networkPassphrase = ssm.StringParameter.valueForStringParameter(
      this,
      `/prices/${envName}/stellar-network-passphrase`,
    );

    // ---------------------------------------------------------------
    // SQS DLQ + prices ingest queue (prices-owned doorbell source)
    // ---------------------------------------------------------------
    this.ingestDlq = new sqs.Queue(this, 'PricesIngestDlq', {
      queueName: ingestDlqName(envName),
      retentionPeriod: cdk.Duration.days(DLQ_RETENTION_DAYS),
    });

    this.ingestQueue = new sqs.Queue(this, 'PricesIngestQueue', {
      queueName: ingestQueueName(envName),
      // MUST be >= the Lambda timeout, else SQS redelivers a doorbell
      // the Lambda is still legitimately draining. timeout + 60s margin.
      visibilityTimeout: cdk.Duration.seconds(lp.timeoutSeconds + 60),
      retentionPeriod: cdk.Duration.days(DLQ_RETENTION_DAYS),
      deadLetterQueue: {
        queue: this.ingestDlq,
        maxReceiveCount: lp.maxReceiveCount,
      },
    });

    // ---------------------------------------------------------------
    // SNS fan-out subscription — BE-owned topic → our queue
    // ---------------------------------------------------------------
    // Import the BE topic by ARN (published under the platform SSM key
    // per the SNS decision). Adding the SqsSubscription creates the
    // AWS::SNS::Subscription in THIS stack and attaches the queue
    // resource policy that lets the topic deliver — prices owns the
    // subscription side, BE owns the topic. rawMessageDelivery keeps
    // the body the bare S3 event (our Lambda ignores it regardless).
    const ledgerEventsTopic = sns.Topic.fromTopicArn(
      this,
      'BeLedgerEventsTopic',
      ledgerEventsTopicArn,
    );
    ledgerEventsTopic.addSubscription(
      new snsSubscriptions.SqsSubscription(this.ingestQueue, {
        rawMessageDelivery: true,
      }),
    );

    // ---------------------------------------------------------------
    // Secrets Manager extension layer (mTLS bundle fetch at cold start)
    // ---------------------------------------------------------------
    const secretsExtensionLayer = lambda.LayerVersion.fromLayerVersionArn(
      this,
      'SecretsExtensionLayer',
      secretsManagerLayerArn(awsRegion),
    );

    // ---------------------------------------------------------------
    // Ledger Processor Lambda + SQS event-source-mapping
    // ---------------------------------------------------------------
    this.ledgerProcessorFunction = new lambda.Function(
      this,
      'LedgerProcessorFunction',
      {
        ...pricesLambdaDefaults, // ARM64 + PROVIDED_AL2023 (ADR 0006/0007)
        functionName: ledgerProcessorFunctionName(envName),
        // cargo-lambda emits a single self-contained `bootstrap` binary;
        // PROVIDED_AL2023 custom runtimes always use the `bootstrap`
        // handler name.
        handler: 'bootstrap',
        code: lambda.Code.fromAsset(LEDGER_PROCESSOR_ASSET_DIR),
        role: this.ledgerProcessorRole,
        logGroup: this.ledgerProcessorLogGroup,
        memorySize: lp.memoryMb,
        timeout: cdk.Duration.seconds(lp.timeoutSeconds),
        // Load-bearing: serial execution is the ordering guarantee. The
        // reconcile loop reads a cursor and advances it; two concurrent
        // invocations would race it. validateConfig pins this to 1.
        reservedConcurrentExecutions: lp.reservedConcurrency,
        tracing: lambda.Tracing.ACTIVE,
        layers: [secretsExtensionLayer],
        environment: {
          ENV_NAME: envName,
          RUST_LOG: 'info',
          // Source bucket for ledger XDR objects. The Lambda derives S3
          // keys from ledger numbers (Galexie scheme) and HEAD/GETs this
          // bucket; it does NOT parse the SQS doorbell body.
          BUCKET_NAME: ledgerBucketName,
          // mTLS endpoint (Caddy host on the Hetzner box).
          CH_DOMAIN: chDomain,
          // Required by xdr-parser's network-id cache (SAC derivation).
          STELLAR_NETWORK_PASSPHRASE: networkPassphrase,
          // Single {cert,key,ca} bundle secret (task 0052/0063). Task 0052's
          // clickhouse client crate reads exactly this one env var
          // (`MTLS_SECRET_NAME`) and parses the JSON bundle via the extension
          // — see packages/prices-clickhouse/src/mtls.rs:233. Name is derived
          // from the shared mtlsSecretName helper, so it can't drift from the
          // SecretsStack publication or the operator's create-secret.
          MTLS_SECRET_NAME: this.ledgerProcessorMtlsSecretName,
          // First-run bootstrap seed for the durable cursor (task 0064). main.rs
          // seeds `prices.ingest_cursor` from this ONLY when the table is empty
          // (a genuine first run); thereafter the persisted ClickHouse value is
          // authoritative and survives execution-environment recycles.
          INITIAL_CURSOR: initialCursor,
          // Max contiguous ledgers per reconcile run (bounds fetch+decode
          // against the Lambda timeout).
          MAX_ITERATIONS: String(lp.maxIterations),
          // In-memory caching in the secrets extension — repeat reads in
          // one execution environment hit RAM, not Secrets Manager.
          PARAMETERS_SECRETS_EXTENSION_CACHE_ENABLED: 'true',
        },
      },
    );

    // batchSize 1 mirrors BE (the doorbell body is ignored, so larger
    // batches buy nothing under concurrency=1). reportBatchItemFailures
    // lets the handler fail just the offending doorbell; SQS redelivers
    // it up to maxReceiveCount, then it lands in the DLQ.
    //
    // We deliberately do NOT set the ESM `maxConcurrency`. AWS requires
    // 2 ≤ maxConcurrency ≤ the function's reserved concurrency; with the
    // load-bearing reservedConcurrency=1 (the serial-ordering guarantee,
    // enforced in types.ts) there is no legal value — the API rejects it with
    // "MaximumConcurrency: 2 is greater than Function Reserved Concurrency: 1".
    // reservedConcurrency=1 already caps execution to a single concurrent
    // invocation (the ordering guarantee); the ESM's default poller scaling is
    // throttled down to that 1, and any over-poll re-drives are bounded by the
    // queue's maxReceiveCount → DLQ. Mirrors BE's compute-stack (no maxConcurrency).
    this.ledgerProcessorFunction.addEventSource(
      new lambdaEventSources.SqsEventSource(this.ingestQueue, {
        batchSize: lp.sqsBatchSize,
        reportBatchItemFailures: true,
      }),
    );
    createRollbackSchedule(this, envName, this.ledgerProcessorFunction);

    // ---------------------------------------------------------------
    // IAM — S3 read on BE's bucket (same-account → plain IAM grant, no
    // bucket policy from BE) + CloudWatch lag metric + X-Ray.
    // ---------------------------------------------------------------
    const ledgerBucket = s3.Bucket.fromBucketAttributes(this, 'LedgerBucket', {
      bucketArn: ledgerBucketArn,
      bucketName: ledgerBucketName,
    });
    ledgerBucket.grantRead(this.ledgerProcessorRole);

    // grantRead on a bucket imported by attributes (no `encryptionKey`)
    // cannot infer an SSE-KMS key, so it adds no kms:Decrypt. If BE's
    // bucket is KMS-encrypted, every GetObject would 403 (AccessDenied) —
    // which S3Fetcher maps to a hard error that DLQ's the doorbell, not a
    // gap. Grant decrypt explicitly when the key ARN is configured.
    if (lp.bucketKmsKeyArn) {
      this.ledgerProcessorRole.addToPrincipalPolicy(
        new iam.PolicyStatement({
          sid: 'DecryptLedgerObjects',
          actions: ['kms:Decrypt'],
          resources: [lp.bucketKmsKeyArn],
        }),
      );
    }

    this.ledgerProcessorRole.addToPrincipalPolicy(publishIngestMetrics());
    // The same grant, from the box's address only, for the processor on the box
    // (task 0367, step 1c). The address is an operator seed (infra/README.md
    // §5): it stays out of this repo, and a changed one needs a deploy.
    createBoxMetricsUser(
      this,
      envName,
      ssm.StringParameter.valueForStringParameter(
        this,
        `/prices/${envName}/box-ip`,
      ),
    );
    this.ledgerProcessorRole.addToPrincipalPolicy(
      new iam.PolicyStatement({
        sid: 'XRayWrite',
        actions: ['xray:PutTraceSegments', 'xray:PutTelemetryRecords'],
        resources: ['*'],
      }),
    );

    // ---------------------------------------------------------------
    // API Handler: baseline role + log group (Function lands in 0040)
    // ---------------------------------------------------------------
    this.apiHandlerRole = createPricesLambdaRole(this, 'ApiHandlerRole', {
      config,
      accountId,
      mtlsSecretName: this.apiHandlerMtlsSecretName,
    });
    this.apiHandlerLogGroup = new logs.LogGroup(this, 'ApiHandlerLogGroup', {
      logGroupName: lambdaLogGroupName(envName, 'api-handler'),
      retention: PRICES_LAMBDA_LOG_RETENTION,
      removalPolicy: PRICES_LAMBDA_LOG_REMOVAL_POLICY,
    });

    // Read on the portal's Discord OAuth bundle (task 0186). Added here rather
    // than in `createPricesLambdaRole`'s baseline: every prices Lambda needs its
    // own mTLS material, but exactly one of them terminates an OAuth flow, and a
    // client secret readable by the cleanup worker is a client secret with a
    // wider blast radius than it needs.
    //
    // The grant is on the by-name wildcard ARN, so it does not require the
    // secret to exist at synth time. That WAS harmless because a closed portal
    // never asked; with `PORTAL_ENABLED` true (task 0194) the read happens on
    // the first portal request per execution environment (task 0311), and a
    // missing or misnamed secret answers that request as unavailable with a
    // `portal sources failed to load` error log; the first request after a
    // 2 s cooldown retries, and nothing stays closed. See the deploy-gate
    // note on `PORTAL_ENABLED` below and
    // `packages/prices-api/src/portal/sources.rs`.
    this.apiHandlerRole.addToPrincipalPolicy(
      new iam.PolicyStatement({
        sid: 'ReadPortalOauthSecret',
        actions: ['secretsmanager:GetSecretValue'],
        resources: [
          mtlsSecretArnFromParts(
            awsRegion,
            accountId,
            this.portalOauthSecretName,
          ),
        ],
      }),
    );

    // Read on the API hub's token secret (task 0348), the same shape as the
    // OAuth grant above: this one function, this one secret, by its
    // wildcard-suffixed ARN, so the grant needs no secret at synth. Nothing in
    // the baseline covers it — the name is not under `prices/` (see
    // `hubTokenSecretName`). The default `aws/secretsmanager` key encrypts it
    // (the create command in the hub's README names no KMS key), so no
    // `kms:Decrypt` is needed, as for the OAuth secret.
    //
    // A missing secret, or this grant missing, closes the contract only: the
    // hub's four routes answer `503 hub_unconfigured` and the api-handler logs
    // `the hub contract's secret did not load` naming
    // `PORTAL_HUB_SECRET_NAME`; the first hub call after a 2 s cooldown reads
    // again. The portal, `/api/config` and `/v1` are unaffected, and the
    // portal-load-failed alarm does not fire for it
    // (`packages/prices-api/src/portal/sources.rs`, `HubSource`).
    this.apiHandlerRole.addToPrincipalPolicy(
      new iam.PolicyStatement({
        sid: 'PortalReadHubTokenSecret',
        actions: ['secretsmanager:GetSecretValue'],
        resources: [
          mtlsSecretArnFromParts(
            awsRegion,
            accountId,
            this.portalHubSecretName,
          ),
        ],
      }),
    );

    // Read on the x402 facilitator's API key, the same shape again.
    // Without the secret, payments go without a key.
    if (config.x402) {
      this.apiHandlerRole.addToPrincipalPolicy(
        new iam.PolicyStatement({
          sid: 'ReadX402ApiKeySecret',
          actions: ['secretsmanager:GetSecretValue'],
          resources: [
            mtlsSecretArnFromParts(
              awsRegion,
              accountId,
              x402ApiKeySecretName(envName),
            ),
          ],
        }),
      );
    }

    // ---------------------------------------------------------------
    // Self-service API keys (task 0187) — API Gateway CONTROL plane.
    // ---------------------------------------------------------------
    //
    // All eight calls the portal makes: five on `/apikeys`, and the three
    // `/usageplans` grants at the end of this section — `GET /usageplans`
    // (task 0311's `GetUsagePlans` by key), `GET /usageplans/*/usage`
    // (`GetUsage` on the key's own plan) and `POST /usageplans/*/keys` (the
    // attach). Task 0194 audits the set as one policy.
    //
    // The `/usageplans` three used to live in `ApiGatewayStack`, as the
    // standalone policy `PortalAttachKeyToFreePlan`, because they named the
    // free plan's id and importing it here would close the Compute -> Gateway
    // -> Compute cycle described on `portalFreePlanParameterName` above. Since
    // task 0311 they name no id, and they MUST be here: the new handler calls
    // `GetUsagePlans` on every sign-in and every dashboard load, and this stack
    // deploys FIRST (the Makefile's cross-stack rule, and `deploy --all`'s own
    // order). A grant in `ApiGatewayStack` would reach IAM only after the code
    // that needs it — every sign-in and dashboard broken for the whole
    // ApiGateway deploy, and for good if that deploy rolled back (review
    // CR-01). Here, the role's default policy and the Function are one
    // CloudFormation update, and CDK makes the Function depend on the policy.
    //
    // Control-plane ARNs carry no account id — `arn:aws:apigateway:<region>::`
    // with a doubled colon — and the resource is the API's own path.
    //
    // **Three limits, and only two of them are forced.** Recorded here rather
    // than in a commit message because they are the boundary of what this
    // policy can be — and because task 0194's IAM audit reads this comment as
    // its statement of intent. A sentence here that is wrong is an audit that
    // passes without asking the question.
    //
    // 1. **`POST /apikeys` cannot be narrowed.** There is no ARN for "keys this
    //    function created", so the grant to create a key is a grant to create
    //    any key. Mitigated by what the code does with it — one deterministic
    //    name per Discord id, attached only to the self-service plan — and by
    //    the `ManagedBy=prices-portal` tag every created key carries, which is
    //    what makes them answerable after the fact.
    // 2. **`GET /apikeys` cannot be narrowed either, and it is the biggest of
    //    the three.** The reconciler needs the collection (see the sid below),
    //    and a collection has one ARN: there is no per-key form of it, and tag
    //    conditions do not apply to a list. `GetApiKeys` accepts
    //    `includeValues=true`, so this grant permits reading the VALUE of every
    //    API key in the account — the partner keys on `/v1/` included, which are
    //    not this feature's to see. The handler asks for `includeValues=false`
    //    on every listing (`Gateway::list_named`, asserted by
    //    `the_listing_never_requests_key_values`), so the exposure is what an
    //    attacker with code execution in this Lambda would gain, not what the
    //    feature does. Worth stating precisely because it is easy to read the
    //    list of verbs as harmless next to `DELETE`.
    // 3. **`PATCH` on `/apikeys/*` IS narrowed by tag; `GET` and `DELETE` are
    //    still not.** The path wildcard is forced on all three — AWS generates
    //    the key id, so it is unknowable at synth time — but API Gateway
    //    supports `aws:ResourceTag/${TagKey}` conditions on per-key
    //    control-plane actions
    //    (docs.aws.amazon.com/apigateway/latest/developerguide/apigateway-tagging-iam-policy.html),
    //    and every key this feature creates carries `ManagedBy=prices-portal`
    //    from the create call.
    //
    //    **The new verb is born narrow.** `PATCH` is task 0191's and nothing
    //    depends on it being account-wide, so it gets the condition in the same
    //    change that grants it — an unconditioned per-key patch could rename any
    //    key in the account into a portal name the reconciler would then adopt
    //    and reveal, or re-enable a key its owner revoked. It lives in its own
    //    statement for exactly this reason: a condition on a shared statement
    //    would silently reach the two verbs below.
    //
    //    **`GET` and `DELETE` stay as task 0187 left them — deliberately.** The
    //    condition that would reduce "read or delete any API key in the account,
    //    including a partner's" to "one this portal made" is still available and
    //    still unwritten, and it is still **task 0194**'s, which owns the IAM
    //    audit and can verify it against the deployed stack rather than a synth.
    //    Writing it here would be a behaviour change to two shipped code paths
    //    smuggled into a feature slice: an exact-name key created BY HAND in the
    //    console is untagged, and adoption is decided by NAME
    //    (`naming::exact_matches` + `current_key`), not by tag — so such a key is
    //    still listed (the collection grant below carries no condition), still
    //    ranked winner, still attached, and only then `AccessDenied`s on
    //    `GetApiKey includeValue=true`. The visitor gets a permanent `502` on a
    //    key the portal chose for them. Adopting a console-created key is a
    //    documented requirement of 0187; retiring it is a decision 0194 makes
    //    with the audit in hand, not a side effect of shipping a revoke.
    //
    //    Until then, the guard that actually holds on those two is in the
    //    handler (`portal/keys/naming.rs`), which never ranks or deletes a key
    //    whose name is not exactly the caller's — a guard in code, on a grant
    //    that is account-wide in IAM.
    //
    // 4. **Tagging on create is a fourth grant, and it was missing.** Found
    //    2026-08-31 by task 0194's first real sign-in on the sign-off host:
    //    `CreateApiKey` with `tags` is authorised as `apigateway:PUT` on
    //    `/tags/<url-encoded /apikeys/*>`, separately from `POST /apikeys`, and
    //    without it every issue attempt ended in `AccessDeniedException` —
    //    the Lambda had never created a key in production; the one key that
    //    existed came from a local run under operator credentials. An earlier
    //    revision of this comment listed `PUT /tags/*` under "deliberately
    //    NOT here (the portal never re-tags a key)": true of re-tagging, false
    //    of creating, and the reason the audit's IAM check passed a policy
    //    that could not do its job. Born narrow: `aws:RequestTag/ManagedBy`
    //    must be `prices-portal` and the tag keys are the two the create
    //    call sets (`TAG_MANAGED_BY`, `TAG_ISSUED_BY` in `keys/gateway.rs`).
    //    What the condition does NOT do: IAM cannot tell tag-on-create from
    //    tag-later on this action, so the grant also lets this role stamp
    //    `ManagedBy=prices-portal` on an existing key — which is the tag limit
    //    3's `PATCH` trusts. The handler has no `TagResource` call path, so
    //    this is again exposure under code execution, not feature behaviour.
    //
    // What is deliberately NOT here: `apigateway:*`, `PUT /tags/*` on anything
    // but API keys, and any grant on `/usageplans` beyond the three below
    // (list by key, any plan's usage, attach to any plan) — each states there
    // what it does not reach (`GET /usageplans/{id}`, `DELETE`, `PATCH`).
    //
    // `DELETE` **is** here, and it is this slice's: the reconciler removes
    // duplicate keys after a double-submit ("keep the earliest createdDate,
    // DeleteApiKey the rest").
    //
    // `PATCH` on `/apikeys/*` is task 0191's: `UpdateApiKey(enabled=false)`,
    // the revocation behind "Replace my key". Disable rather than delete,
    // because the disabled key IS the record of the revocation — its
    // `lastUpdatedDate` is what refuses a re-issue inside the same quota
    // period, and there is no registry (task 0190) to hold that fact
    // otherwise. The handler sends exactly one patch operation,
    // `replace /enabled false`; it never re-enables, renames or re-tags a
    // key, and `PATCH` on `/apikeys/*` cannot reach a usage plan or a stage.
    this.apiHandlerRole.addToPrincipalPolicy(
      new iam.PolicyStatement({
        sid: 'PortalCreateAndListApiKeys',
        actions: ['apigateway:POST', 'apigateway:GET'],
        resources: [`arn:aws:apigateway:${awsRegion}::/apikeys`],
      }),
    );
    this.apiHandlerRole.addToPrincipalPolicy(
      new iam.PolicyStatement({
        sid: 'PortalTagApiKeysOnCreate',
        actions: ['apigateway:PUT'],
        // The tagging resource for "any API key", in the URL-encoded form the
        // service names in its own AccessDenied message (limit 4 above).
        resources: [
          `arn:aws:apigateway:${awsRegion}::/tags/arn%3Aaws%3Aapigateway%3A${awsRegion}%3A%3A%2Fapikeys%2F*`,
        ],
        conditions: {
          StringEquals: { 'aws:RequestTag/ManagedBy': 'prices-portal' },
          'ForAllValues:StringEquals': {
            'aws:TagKeys': ['ManagedBy', 'IssuedBy'],
          },
        },
      }),
    );
    this.apiHandlerRole.addToPrincipalPolicy(
      new iam.PolicyStatement({
        sid: 'PortalReadAndDeleteOwnApiKeys',
        actions: ['apigateway:GET', 'apigateway:DELETE'],
        resources: [`arn:aws:apigateway:${awsRegion}::/apikeys/*`],
      }),
    );
    this.apiHandlerRole.addToPrincipalPolicy(
      new iam.PolicyStatement({
        sid: 'PortalDisableOwnApiKeys',
        actions: ['apigateway:PATCH'],
        resources: [`arn:aws:apigateway:${awsRegion}::/apikeys/*`],
        // See limit 3 above: the revoke touches portal-made keys only, and
        // this condition is on the new verb ALONE — do not fold this statement
        // back into the one above.
        //
        // ⚠️ **What this condition is worth, stated so it is not over-read**
        // (task 0194's review). It is a guard against THIS code disabling a
        // key it did not make — a reconciler bug, a mis-parsed id, a future
        // caller passing the wrong ARN — and it is a good one. It is not a
        // containment boundary against a compromised handler, because
        // `PortalTagApiKeysOnCreate` above lets this same role write
        // `ManagedBy=prices-portal` onto a key of its choosing, and
        // `aws:ResourceTag` is evaluated after that write. Two calls, and the
        // guard is satisfied. IAM cannot close that: `apigateway:PUT` on
        // `/tags/…/apikeys/*` has no condition key distinguishing tagging a
        // key being created from tagging one that already exists, and the
        // create itself cannot be scoped to a key that does not exist yet
        // (limit 1). So the honest reading of the pair is: the portal's role
        // can reach any API key in the account if it runs code we did not
        // write. What bounds that is not this line — it is that `POST
        // /apikeys` is limit 1 with its own mitigation, that the only keys
        // worth reaching are on a plan this role cannot detach, and that a
        // `PUT /tags` not preceded by a `CreateApiKey` is visible in
        // CloudTrail. The detective control is the follow-up; the condition
        // stays because a guard against our own mistakes is the failure mode
        // that actually happens.
        conditions: {
          StringEquals: { 'aws:ResourceTag/ManagedBy': 'prices-portal' },
        },
      }),
    );

    // The portal's `/usageplans` grants (tasks 0187, 0188, widened by 0311).
    // Three statements, and they are the whole set. Task 0188's decision 1 was
    // "one plan's ARN, nothing wider"; task 0311 widens it deliberately,
    // because the dashboard must state the key's OWN plan and the usage counted
    // on it, and a rework must keep a paid user on their paid plan:
    //
    // - `GET /usageplans` is `GetUsagePlans?keyId=` — which plans hold this
    //   key. The keyId filter is a query parameter, not a resource, so this
    //   cannot be scoped below the collection. Read-only; it reveals plan
    //   names and limits, never another key.
    // - `GET /usageplans/*/usage` is `GetUsage` on whichever plan the key is
    //   on — paid, free or hand-made. The usage sub-resource does NOT permit
    //   reading a plan itself, listing its keys or changing it.
    // - `POST /usageplans/*/keys` attaches a key. The code only ever attaches
    //   to the free plan or to a previous (revoked) key's plan — and only one
    //   that `GetUsagePlans` reported on OUR API stage (`resolve_target_plan`
    //   in `portal/keys/mod.rs`). Hand-made plans have no ARN known at synth,
    //   hence the wildcard.
    //
    // Deliberately NOT granted:
    // - `GET /usageplans/{id}` to validate the plan at cold start. 0187's
    //   decision 22 rejected cold-start validation (a warm container still
    //   misses a plan that changes under it, and the attach path
    //   disambiguates a dead plan id into `PlanNotFound` loudly), and
    //   `GetUsagePlans` already returns every figure the dashboard shows.
    // - `DELETE`/`PATCH` on a plan or a plan key. The code never moves a key
    //   between plans or changes limits; an operator does, by hand
    //   (docs/runbooks/manual-api-key-tier.md).
    // - `GET /usageplans/*/keys`. Nothing lists a plan's members.
    //
    // A `sid` on every statement is load-bearing: cdk.json enables
    // `@aws-cdk/aws-iam:minimizePolicies`, which merges sid-less statements —
    // the two GETs would collapse into one and the set would stop reading as
    // three.
    this.apiHandlerRole.addToPrincipalPolicy(
      new iam.PolicyStatement({
        sid: 'PortalListUsagePlansByKey',
        actions: ['apigateway:GET'],
        resources: [`arn:aws:apigateway:${awsRegion}::/usageplans`],
      }),
    );
    this.apiHandlerRole.addToPrincipalPolicy(
      new iam.PolicyStatement({
        sid: 'PortalReadAnyPlanUsage',
        actions: ['apigateway:GET'],
        resources: [`arn:aws:apigateway:${awsRegion}::/usageplans/*/usage`],
      }),
    );
    this.apiHandlerRole.addToPrincipalPolicy(
      new iam.PolicyStatement({
        sid: 'PortalAttachKeyToAnyPlan',
        actions: ['apigateway:POST'],
        resources: [`arn:aws:apigateway:${awsRegion}::/usageplans/*/keys`],
      }),
    );

    // The usage-plan id, read on the first portal request per execution
    // environment (task 0311).
    //
    // **Currently redundant, and kept deliberately.** The baseline role already
    // carries `ReadSsmNamespaces`, which grants `ssm:GetParameter` across the
    // whole `/prices/${envName}/*` namespace — so this statement adds no access
    // today. It names the one parameter this feature depends on, so that
    // narrowing that baseline (which task 0194 may well want to) does not
    // silently break key issuance at the next portal load. Stated rather than
    // left implicit, because an IAM statement that looks like the reason
    // something works, while something broader is the actual reason, is worse
    // than no statement at all.
    this.apiHandlerRole.addToPrincipalPolicy(
      new iam.PolicyStatement({
        sid: 'PortalReadFreePlanIdParameter',
        actions: ['ssm:GetParameter'],
        resources: [
          `arn:aws:ssm:${awsRegion}:${accountId}:parameter${this.portalFreePlanParameterName}`,
        ],
      }),
    );

    // The REST API id, read with the plan id (task 0311) — `plan_of` keeps only
    // the usage plans whose apiStages name this API + stage. Currently
    // redundant and kept deliberately, for exactly the reason stated on
    // `PortalReadFreePlanIdParameter` above: the baseline's
    // `ReadSsmNamespaces` already covers `/prices/${envName}/*`, and this
    // statement names the parameter the portal depends on, stated rather than
    // implied, so a narrowed baseline cannot silently fail every portal load
    // from the next one on.
    this.apiHandlerRole.addToPrincipalPolicy(
      new iam.PolicyStatement({
        sid: 'PortalReadApiGatewayIdParameter',
        actions: ['ssm:GetParameter'],
        resources: [
          `arn:aws:ssm:${awsRegion}:${accountId}:parameter/prices/${envName}/api-gateway-id`,
        ],
      }),
    );

    // The eligibility gate's two knobs (task 0189), read at runtime — per
    // issuance, not at the portal's load alone. The same currently-redundant-and-kept
    // reasoning as `PortalReadFreePlanIdParameter` above: the baseline's
    // `ReadSsmNamespaces` already covers `/prices/${envName}/*`, and this
    // statement names the two parameters the gate depends on so a narrowed
    // baseline cannot silently break issuance.
    //
    // **CDK must never CREATE these parameters** — no `ssm.StringParameter`,
    // and no `valueForStringParameter` (which freezes the value into the
    // template at deploy time, defeating "tunable without a redeploy"). A
    // CloudFormation-managed parameter is CDK-owned, so the next `cdk deploy`
    // silently restores the committed value — which, after task 0179 points
    // production at the real Stellar guild, would un-flip it back to the test
    // guild. The operator seeds both values at deploy prep (runbook §2a), the
    // same ownership split as the OAuth secret. CI pins the rule:
    // `verify-openapi-routes.mjs` check 7 refuses any `AWS::SSM::Parameter`
    // with either name in any synthesized template.
    this.apiHandlerRole.addToPrincipalPolicy(
      new iam.PolicyStatement({
        sid: 'PortalReadEligibilityParameters',
        actions: ['ssm:GetParameter'],
        resources: [
          `arn:aws:ssm:${awsRegion}:${accountId}:parameter/prices/${envName}/discord-guild-id`,
          `arn:aws:ssm:${awsRegion}:${accountId}:parameter/prices/${envName}/min-account-age-minutes`,
        ],
      }),
    );

    // The single axum api-handler (ADR 0008). Reads as `prices_reader` over
    // mTLS; reuses the same `chDomain` SSM value + secrets extension layer as
    // the ledger processor. No `API_KEYS` env → the in-app key gate stays
    // DISARMED; the per-key rate and monthly quota are enforced at the API
    // Gateway usage plan (ADR 0008; limits set by task 0157 —
    // `pricingApiFreePlanRateLimit` / `pricingApiFreePlanMonthlyQuota`, not the design
    // doc's 100 req/s — and, for a key an operator moved, by the paid plan it
    // is on, `pricingApiPaidPlans`, task 0311). `reservedConcurrentExecutions` is the optional SLO escape
    // hatch (only set when configured). API Gateway grants invoke via the
    // integration's resource policy (no role-cycle, unlike the SQS ESM above).
    //
    // No `loggingFormat`: the function logs in Lambda's Text format, so each
    // JSON line the tracing subscriber writes reaches CloudWatch untouched,
    // and ObservabilityStack's portal-load-failed metric filter (tasks 0249,
    // 0311) matches it on `$.fields.message`. AWS documents that JSON format does
    // not re-encode lines that are already JSON, so switching would likely
    // still match — but that is a claim, not a measurement: after ANY change
    // to how this function's logs reach CloudWatch, re-prove the filter with
    // `aws logs test-metric-filter` on a line the deployed function wrote.
    const apiHandler = config.apiHandler;
    this.apiHandlerFunction = new lambda.Function(this, 'ApiHandlerFunction', {
      ...pricesLambdaDefaults, // ARM64 + PROVIDED_AL2023 (ADR 0006/0007)
      functionName: `prices-${envName}-api-handler`,
      handler: 'bootstrap',
      code: lambda.Code.fromAsset(API_HANDLER_ASSET_DIR),
      role: this.apiHandlerRole,
      logGroup: this.apiHandlerLogGroup,
      memorySize: apiHandler.memoryMb,
      timeout: cdk.Duration.seconds(apiHandler.timeoutSeconds),
      ...(apiHandler.reservedConcurrency !== undefined
        ? { reservedConcurrentExecutions: apiHandler.reservedConcurrency }
        : {}),
      tracing: lambda.Tracing.ACTIVE,
      layers: [secretsExtensionLayer],
      environment: {
        ENV_NAME: envName,
        RUST_LOG: 'info',
        CH_DOMAIN: chDomain,
        // Reader bundle ({cert,key,ca}) for CH user prices_reader.
        MTLS_SECRET_NAME: this.apiHandlerMtlsSecretName,
        // Build the mTLS CH client eagerly at cold start (primes the pool).
        CH_ENABLED: 'true',
        // Onboarding portal OPEN (task 0194, 2026-08-28). Task 0183 shipped it
        // dark and this is the one-word diff that flag was designed to be:
        // there is one environment and it is production — `envName` is typed
        // 'production' and `infra/envs/` holds only production.json — so every
        // portal slice (0184-0195) became publicly reachable the moment this
        // changed. Reversing it is the same one word plus a deploy; nothing
        // opening creates has to be unwound to close it again.
        //
        // ⚠️ **This value is a deploy gate, not just a flag.** With it true the
        // handler resolves the portal's configuration on the first portal
        // request per execution environment (the `/config` probe triggers
        // it; task 0311), from FIVE concurrent reads — `load_portal_sources`
        // in `config.rs`, called by `portal/sources.rs` — and the portal
        // answers as open only once every one of them has succeeded:
        //
        // 1. `portal_oauth_from_env` (`config.rs`) on the Discord OAuth secret
        //    named by `PORTAL_OAUTH_SECRET_NAME` — operator-created, runbook §2
        // 2. `portal_keys_from_env` (`config.rs`) on the SSM parameter named by
        //    `PORTAL_FREE_PLAN_PARAM`, i.e.
        //    `/prices/{env}/pricing-api-free-plan-id`. This one is NOT
        //    operator-seeded and is easy to miss: it is published by
        //    `ApiGatewayStack`, which DEPENDS ON this stack and therefore
        //    deploys AFTER it. On a fresh environment, or any time the usage
        //    plan is replaced or renamed, this stack can be live with the flag
        //    true while the parameter does not yet exist. Deploy order matters
        //    here
        // 3. + 4. `portal_eligibility_from_env`'s probe (`portal/eligibility.rs`) on
        //    `/prices/{env}/discord-guild-id` and
        //    `/prices/{env}/min-account-age-minutes` — operator-seeded,
        //    runbook §2a
        // 5. `portal_keys_from_env` again (task 0311), on the SSM parameter named
        //    by `PORTAL_API_ID_PARAM`, i.e. `/prices/{env}/api-gateway-id`.
        //    The same deploy-order caveat as read 2: `ApiGatewayStack`
        //    publishes it and deploys AFTER this stack. It has existed since
        //    the gateway's first deploy, so this bites only a fresh
        //    environment — where read 2 already fails the load until
        //    `ApiGatewayStack` has deployed once, so this read adds no new
        //    failure there.
        //
        // A failed read answers THAT request as unavailable (`/config`
        // `enabled: false`, `503` on the portal's other routes) and logs
        // `portal sources failed to load`, naming the variable, on the
        // api-handler; the first portal request after a 2 s cooldown
        // retries, so nothing stays closed and no recycle is needed. It never touches init: `/v1` cold
        // starts read none of these (task 0311). So deploying this ahead of
        // the operator steps ships a portal whose `/config` answers
        // `enabled: false` on each call until the missing source exists, not
        // a data-API outage — and each failed load pages as
        // `prices-${env}-api-handler-portal-load-failed` (ObservabilityStack,
        // tasks 0249, 0311). The runbook's `/config` probe after the deploy
        // remains the deploy-time check, and it now itself triggers the
        // load. Runbook `portal-oauth-deploy-prep.md` §2, §2a and §5 are the
        // steps; task 0194's audit is what verifies they were run.
        PORTAL_ENABLED: 'true',
        // The NAME of the portal's Discord OAuth bundle, never its value
        // (task 0186; ADR 0007's precedent, audited by Tranche 3 AC 6). The
        // handler reads the value through the Parameters & Secrets extension
        // layer already attached above — the same mechanism, the same cache, the
        // same "no secret in an env var" rule as `MTLS_SECRET_NAME`.
        //
        // Set unconditionally, which is what kept opening the portal to the
        // one-word diff above rather than a two-line change made under time
        // pressure. With the flag now true the read is no longer conditional:
        // this name resolving to a missing secret fails read 1 of the five
        // portal-load reads listed on `PORTAL_ENABLED`.
        PORTAL_OAUTH_SECRET_NAME: this.portalOauthSecretName,
        // The NAME of the API hub's token secret (task 0348), never its value:
        // the hub's four calls under `/api/hub/v1/` verify their bearer token
        // against it. Read through the same extension on the first hub call
        // per execution environment, awaited beside the portal's five reads
        // but NOT one of them — it is not a deploy gate: a missing secret
        // answers the hub's calls `503 hub_unconfigured` and changes nothing
        // else (see `PortalReadHubTokenSecret` above). A successful read is
        // kept for the environment's life, so changing the value needs a
        // recycle on this side: the order is in
        // `docs/runbooks/hub-contract.md`. The local seam `PORTAL_HUB_SECRET`
        // (the JSON itself) is compiled out of this build.
        PORTAL_HUB_SECRET_NAME: this.portalHubSecretName,
        // The NAME of the SSM parameter holding the `pricing-api-free` usage
        // plan id (task 0187) — see `portalFreePlanParameterName` for why it is
        // a name, why it is not a cross-stack reference, and why it is not
        // hard-coded. Read through the same extension layer, on the first
        // portal request per execution environment — with `PORTAL_ENABLED`
        // now true the control-plane client is built in every process that
        // serves the portal, and this read is read 2 of the five listed on
        // `PORTAL_ENABLED`, the one whose parameter `ApiGatewayStack` publishes
        // after this stack deploys.
        //
        // Set unconditionally alongside `PORTAL_OAUTH_SECRET_NAME`, and for the
        // same reason: opening the portal stayed a one-word diff.
        PORTAL_FREE_PLAN_PARAM: this.portalFreePlanParameterName,
        // The NAME of the SSM parameter holding the REST API id, and the stage
        // name (task 0311) — see `portalFreePlanParameterName` for why a name
        // and not a cross-stack reference. `GetUsagePlans?keyId=` returns every
        // plan holding the key, across every API in the account (the loadtest
        // and partner plans share it); the backend keeps only the plans whose
        // apiStages contain this (apiId, stage). The stage name IS `envName`
        // (`ApiGatewayStack`'s `stageName`), so it is a literal. Read 5 of the
        // five listed on `PORTAL_ENABLED`.
        PORTAL_API_ID_PARAM: `/prices/${envName}/api-gateway-id`,
        PORTAL_API_STAGE: envName,
        // The NAMES of the eligibility gate's two SSM parameters (task 0189):
        // which Discord guild membership is checked against, and the minimum
        // account age in minutes. Names, never values — the handler resolves
        // them through the extension **per issuance**, so an operator's
        // `aws ssm put-parameter` takes effect without a redeploy (bounded
        // only by the extension's ~5 min cache). The values are
        // operator-seeded and deliberately NOT CloudFormation resources — see
        // the `PortalReadEligibilityParameters` statement above for the
        // un-flip-after-0179 hazard that rule prevents. Set unconditionally,
        // same one-word-diff reasoning as the two names above.
        PORTAL_GUILD_ID_PARAM: `/prices/${envName}/discord-guild-id`,
        PORTAL_MIN_ACCOUNT_AGE_PARAM: `/prices/${envName}/min-account-age-minutes`,
        // The free plan's per-key rate limit, served by `/config` (task 0188)
        // — the same `pricingApiFreePlanRateLimit` ApiGatewayStack hands to
        // `addUsagePlan`, so the figure stated and the figure the gateway
        // enforces cannot disagree.
        //
        // Since task 0311 the signed-in dashboard no longer states this: it
        // reads the key's OWN plan through `GetUsagePlans` (0311 took the
        // grant 0188 had declined) and shows that plan's figures. This stays
        // for what has no key to ask about — the no-key state and the landing
        // page. While the usage call is unanswered (or failed) the dashboard
        // states no figure at all rather than this one, which a paid key
        // would read as its own (task 0311's review, WR-01). A literal in the
        // bundle would go stale the moment the limit changed.
        // Not a secret, and not conditional on `PORTAL_ENABLED` — same
        // one-word-diff reasoning as the two names above.
        PORTAL_RATE_LIMIT: String(config.pricingApiFreePlanRateLimit),
        PARAMETERS_SECRETS_EXTENSION_CACHE_ENABLED: 'true',
        // Strip the `/{stage}` prefix (`/production`) that API Gateway REST
        // proxy puts in the path, so lambda_http hands axum `/v1/...` (not
        // `/production/v1/...`). Without this every `/v1` route 404s — the axum
        // router is mounted at `/v1`, `/health`, etc. Mirrors BE's api-handler
        // (see BE `crates/api/src/common/edge_lock.rs`). The health check works
        // regardless only because it is a keyless API Gateway mock, not a
        // Lambda route, which is why this went unnoticed until the first real
        // deploy (0040's tests are all in-process `tower::oneshot`).
        AWS_LAMBDA_HTTP_IGNORE_STAGE_IN_PATH: 'true',
        // Stamped into the OpenAPI `servers` block served at /api-docs-json
        // (task 0124). Config-supplied, not derived from `api.url`: this stack
        // is a dependency of ApiGatewayStack, so reading the gateway's URL here
        // would close a Compute → Gateway → Compute cycle. Includes the stage
        // path — see the `apiBaseUrl` validation in types.ts.
        API_BASE_URL: config.apiBaseUrl,
        // The origin the portal's bundle is served from (task 0194). The
        // backend now has a hostname of its own (`apiDomain`, in
        // `api-gateway-stack.ts`) and the bundle calls it cross-origin, so the
        // handler needs to know the one origin to name in
        // `Access-Control-Allow-Origin` and the host to send the sign-in
        // round-trip back to — the callback runs here, the page lives there.
        // Unset would mean a same-origin deployment; production is not one.
        PORTAL_WEB_ORIGIN: config.portalWebOrigin,
        // The paid routes under `/x402/v1/` (task 0356). Without
        // `X402_PAY_TO` the handler mounts none of them. An address, a network
        // name, two prices and the NAME of the API key's secret: nothing
        // here is a secret, and the service holds no key for the account.
        ...(config.x402
          ? {
              X402_PAY_TO: config.x402.payTo,
              X402_NETWORK: config.x402.network,
              X402_PRICE_USD: config.x402.priceUsd,
              X402_PRICE_HEAVY_USD: config.x402.priceHeavyUsd,
              X402_API_KEY_SECRET_NAME: x402ApiKeySecretName(envName),
            }
          : {}),
      },
    });

    // ---------------------------------------------------------------
    // Outputs
    // ---------------------------------------------------------------
    new cdk.CfnOutput(this, 'LedgerProcessorRoleArn', {
      value: this.ledgerProcessorRole.roleArn,
      description: `Ledger Processor Lambda execution role ARN (${envName})`,
    });
    new cdk.CfnOutput(this, 'LedgerProcessorFunctionArn', {
      value: this.ledgerProcessorFunction.functionArn,
      description: `Prices Ledger Processor Lambda ARN (${envName})`,
    });
    new cdk.CfnOutput(this, 'PricesIngestQueueUrl', {
      value: this.ingestQueue.queueUrl,
      description: `Prices ingest queue URL (${envName})`,
    });
    new cdk.CfnOutput(this, 'PricesIngestDlqUrl', {
      value: this.ingestDlq.queueUrl,
      description: `Prices ingest DLQ URL (${envName})`,
    });
    // ⚠️ Keeps the api-handler role's name exported although, since task
    // 0311, nothing in this app imports it. `ApiGatewayStack`'s deployed
    // template still does — its old `PortalAttachKeyToFreePlan` policy names
    // the role through `Fn::ImportValue` — and this stack deploys FIRST.
    // Without this line CDK would drop the auto-generated export, and
    // CloudFormation refuses to delete an export another stack still imports:
    // the Compute deploy would fail before ApiGateway ever removed the policy.
    // The export name is the one CDK generated for the automatic reference,
    // so the template does not change here. Remove it one release after
    // `ApiGatewayStack` has deployed without the policy.
    this.exportValue(this.apiHandlerRole.roleName);

    new cdk.CfnOutput(this, 'ApiHandlerRoleArn', {
      value: this.apiHandlerRole.roleArn,
      description: `API Handler Lambda execution role ARN (${envName})`,
    });
    new cdk.CfnOutput(this, 'ApiHandlerFunctionArn', {
      value: this.apiHandlerFunction.functionArn,
      description: `API Handler (axum) Lambda ARN (${envName})`,
    });

    cdk.Tags.of(this).add('Project', 'stellar-prices-api');
    cdk.Tags.of(this).add('ManagedBy', 'cdk');
    cdk.Tags.of(this).add('Environment', envName);
  }
}

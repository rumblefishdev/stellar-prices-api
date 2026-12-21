import * as cdk from 'aws-cdk-lib';
import * as cloudwatch from 'aws-cdk-lib/aws-cloudwatch';
import type { Construct } from 'constructs';

// Tasks 0291, 0345 — live dropped trades from a pool missing from
// `prices.pool_registry`. Kept in its own module, with no local imports, so
// `tools/scripts/unregistered-pool-alarm.test.mjs` can pin the shape by loading
// this file directly (the stacks import `./*.js`, which resolve only after an
// infra build).

/** CloudWatch's `AlarmDescription` limit is 1024 characters (task 0288 guard). */
export const UNREGISTERED_POOL_ALARM_DESCRIPTION =
  'The ledger-processor dropped AMM trades from a contract shaped like an Aquarius, Soroswap, Phoenix, SushiSwap V3, Comet or 2-coin Curve pool that is missing from prices.pool_registry (tasks 0291, 0345, 0369). Those trades produce no candle. It stays in ALARM until 24 clean hours pass, so one incident is one ALARM/OK pair. The WARN "dropped trades from pools missing from prices.pool_registry" lists the contracts; read it over the whole ALARM span, since a second pool adds no new message. Fix by path: a factory-announced pool, run events-backfill --discover-pools over the range holding its factory event; a Comet pool has no factory event, add it to STATIC_POOLS (prices-ingest-core/src/static_pools.rs) and deploy. See docs/runbooks/seed-pool-registry.md, then reprice the dropped minutes (docs/runbooks/events-sourced-amm-reprice.md). A contract that is not a pool is a false positive of unregistered_pool_venue: fix the matcher, not the registry.';

/** Hourly sums, ALARM on any one of the last 24: drops keep it firing. */
export const UNREGISTERED_POOL_ALARM_PERIOD = cdk.Duration.hours(1);
export const UNREGISTERED_POOL_ALARM_EVALUATION_PERIODS = 24;

/**
 * The processor counts events shaped like a pool we index from contracts it
 * cannot classify, and publishes `UnregisteredPoolEvents` only when non-zero,
 * so "missing" is the healthy state (NOT_BREACHING).
 *
 * Until task 0345 this was a 5-minute, 1-of-1 alarm: it went OK between bursts
 * while the pool was still unregistered and sent an ALARM and an OK per burst
 * (68 + 67 in the 30 days to 2026-11-17). 1 of 24 hourly periods holds ALARM
 * while drops continue and clears after 24 clean hours.
 */
export function createUnregisteredPoolAlarm(
  scope: Construct,
  envName: string,
): cloudwatch.Alarm {
  return new cloudwatch.Alarm(scope, 'LedgerProcessorUnregisteredPoolAlarm', {
    alarmName: `prices-${envName}-ledger-processor-unregistered-pool`,
    alarmDescription: UNREGISTERED_POOL_ALARM_DESCRIPTION,
    metric: new cloudwatch.Metric({
      namespace: 'Prices/Ingest',
      metricName: 'UnregisteredPoolEvents',
      dimensionsMap: { Environment: envName },
      statistic: 'Sum',
      period: UNREGISTERED_POOL_ALARM_PERIOD,
    }),
    threshold: 1,
    evaluationPeriods: UNREGISTERED_POOL_ALARM_EVALUATION_PERIODS,
    datapointsToAlarm: 1,
    comparisonOperator:
      cloudwatch.ComparisonOperator.GREATER_THAN_OR_EQUAL_TO_THRESHOLD,
    treatMissingData: cloudwatch.TreatMissingData.NOT_BREACHING,
  });
}

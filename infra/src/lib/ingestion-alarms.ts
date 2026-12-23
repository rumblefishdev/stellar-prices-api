import * as cdk from 'aws-cdk-lib';
import * as cloudwatch from 'aws-cdk-lib/aws-cloudwatch';
import type { Construct } from 'constructs';

// Task 0367, step 1e: the two alarms on what the ledger processor on ch-prod-01
// sends about itself. Why these two, what they replaced and what they were
// measured on: lore 0367, notes/G-alarms-on-the-box.md. No local imports, so
// `tools/scripts/ingestion-alarms.test.mjs` can load this file directly.

/** `ingestion-stall` fires above this lag; the dashboard draws the same line. */
export const INGESTION_STALL_SECONDS = 60;

/** Creates both, with `action` on ALARM and on OK. */
export function createIngestionAlarms(
  scope: Construct,
  envName: string,
  action: cloudwatch.IAlarmAction,
): void {
  const metric = (
    metricName: string,
    statistic: string,
    period: cdk.Duration,
  ) =>
    new cloudwatch.Metric({
      namespace: 'Prices/Ingest',
      metricName,
      dimensionsMap: { Environment: envName },
      statistic,
      period,
    });

  const alarms = [
    // The metric is sent at least once a minute while the processor works, so
    // silence is a stall too: BREACHING. The same rule as the explorer's
    // `production-ingestion-stall`.
    new cloudwatch.Alarm(scope, 'IngestionStallAlarm', {
      alarmName: `prices-${envName}-ingestion-stall`,
      alarmDescription:
        "Ingestion is behind or stopped: for 3 minutes the newest ledger the ledger-processor has read was over 60 s old, or it sent no IngestionLagSeconds at all (task 0367). New candles are late or missing. Either no new ledger files come (Galexie; then soroban-block-explorer's production-ingestion-stall fires too), or the processor is stopped, crashing or failing to write to ClickHouse: look for 'reconcile failed' in docker logs prices-ledger-processor-1 on ch-prod-01. Nothing is lost: when the cause is gone it goes on from its cursor. A planned pause fires it too.",
      metric: metric('IngestionLagSeconds', 'Maximum', cdk.Duration.minutes(1)),
      threshold: INGESTION_STALL_SECONDS,
      evaluationPeriods: 3,
      comparisonOperator: cloudwatch.ComparisonOperator.GREATER_THAN_THRESHOLD,
      treatMissingData: cloudwatch.TreatMissingData.BREACHING,
    }),
    // With the store gone the lake keeps the lag low, so the alarm above stays
    // quiet. The metric is sent only when files came from the lake: missing is
    // healthy. One late file is a few reads in one period, not three in a row.
    new cloudwatch.Alarm(scope, 'LakeFallbackAlarm', {
      alarmName: `prices-${envName}-lake-fallback`,
      alarmDescription:
        "The ledger-processor gets its ledger files from SDF's public lake instead of its own store: 10 or more reads (LakeFallbackReads) in each of three 5-minute periods in a row (task 0367). Candles are still written, but the spare is in use: if the lake stops too, ingestion stops. Check the store it reads, versitygw on ch-prod-01: does it answer, does it accept our keys, and does Galexie write new files to it? Expected while a restored database refills.",
      metric: metric('LakeFallbackReads', 'Sum', cdk.Duration.minutes(5)),
      threshold: 10,
      evaluationPeriods: 3,
      comparisonOperator:
        cloudwatch.ComparisonOperator.GREATER_THAN_OR_EQUAL_TO_THRESHOLD,
      treatMissingData: cloudwatch.TreatMissingData.NOT_BREACHING,
    }),
  ];
  for (const alarm of alarms) {
    alarm.addAlarmAction(action);
    alarm.addOkAction(action);
  }
}

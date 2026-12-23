import * as cdk from 'aws-cdk-lib';
import * as events from 'aws-cdk-lib/aws-events';
import * as targets from 'aws-cdk-lib/aws-events-targets';
import type * as lambda from 'aws-cdk-lib/aws-lambda';
import type { Construct } from 'constructs';

// Task 0367, step 1e. No local imports, so
// `tools/scripts/rollback-schedule.test.mjs` can load this file directly.

/**
 * What starts the ledger-processor Lambda if ingestion has to come back to it
 * from the box: by then nothing writes to the explorer's bucket, so no doorbell
 * comes. DISABLED, and it must stay so in this template: the Lambda and the
 * service on the box must never run at once, they race `prices.ingest_cursor`.
 * An operator enables it by hand (docs/runbooks/deploy-ledger-processor.md § Back
 * from the box to this Lambda). Removed with the Lambda in 1f.
 */
export function createRollbackSchedule(
  scope: Construct,
  envName: string,
  ledgerProcessor: lambda.IFunction,
): events.Rule {
  // By default EventBridge keeps retrying a start for 24 h and Lambda for 6 h, so
  // one could still come after the rule is disabled, next to the service. A minute
  // is the shortest either allows, and the next run does the same work. The SQS
  // mapping invokes synchronously: this does not touch it.
  const oneMinute = cdk.Duration.minutes(1);
  ledgerProcessor.configureAsyncInvoke({
    retryAttempts: 0,
    maxEventAge: oneMinute,
  });
  return new events.Rule(scope, 'LedgerProcessorRollbackRule', {
    ruleName: `prices-${envName}-ledger-processor-rollback`,
    description: `Rollback of task 0367 1e: starts the ledger-processor Lambda every minute. Never enable it while the processor runs on the box (${envName})`,
    schedule: events.Schedule.rate(oneMinute),
    enabled: false,
    targets: [
      new targets.LambdaFunction(ledgerProcessor, {
        // The handler takes an SqsEvent and runs once per record: a plain
        // scheduled event does not parse, and no records means no run.
        event: events.RuleTargetInput.fromObject({ Records: [{}] }),
        retryAttempts: 0,
        maxEventAge: oneMinute,
      }),
    ],
  });
}

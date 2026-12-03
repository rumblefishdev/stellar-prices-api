import * as cdk from 'aws-cdk-lib';
import * as cloudwatch from 'aws-cdk-lib/aws-cloudwatch';
import type { Construct } from 'constructs';

/**
 * CloudWatch caps `AlarmDescription` at 1024 characters, and **nothing local
 * enforces it**: `cdk synth` renders an over-long description happily, the
 * template is valid CloudFormation, and the request is only rejected by the
 * CloudWatch API mid-deploy — after some alarms in the stack have already been
 * created (task 0204, 2026-08-20; three `usd-stranded` rungs at ~1250 chars).
 *
 * ⚠️ The alarms in ObservabilityStack carry deliberately long, runbook-style
 * descriptions, because an operator reading Slack at 03:00 has nothing else.
 * That is worth keeping — but it means this ceiling will be hit again, and a
 * failure discovered at deploy time is the most expensive place to discover it.
 *
 * So the check runs at synth: a walk of the construct tree that throws with the
 * offending alarm and its length. It walks the whole `App` (called from
 * `app.ts`), so EventBridgeStack's per-worker `-errors` alarms
 * (`createWorkerLambda`) and any stack added later are measured too — until
 * task 0288 only ObservabilityStack was walked.
 *
 * It walks the L1 resources, `CfnAlarm` and `CfnCompositeAlarm`, so an L2
 * `cloudwatch.Alarm` (whose default child is a `CfnAlarm`), a raw `CfnAlarm`
 * and a composite alarm are all covered; the 1024 limit is the same for each.
 *
 * A description must resolve to a plain string. One built from a token (a
 * function name, `Fn::Join`) resolves to an intrinsic object whose length
 * cannot be known until deploy, so it is REFUSED rather than measured — before
 * PR #435's review it silently counted as 0 and always passed.
 */
export function assertAlarmDescriptionsFitCloudWatch(scope: Construct): void {
  const MAX = 1024;
  const alarms = scope.node
    .findAll()
    .filter(
      (c): c is cloudwatch.CfnAlarm | cloudwatch.CfnCompositeAlarm =>
        c instanceof cloudwatch.CfnAlarm ||
        c instanceof cloudwatch.CfnCompositeAlarm,
    )
    .map((cfn) => {
      const description = cdk.Stack.of(cfn).resolve(
        cfn.alarmDescription,
      ) as unknown;
      return {
        name: cfn.alarmName ?? cfn.node.path,
        description,
      };
    });

  const unmeasurable = alarms.filter(
    (a) => a.description !== undefined && typeof a.description !== 'string',
  );
  if (unmeasurable.length > 0) {
    throw new Error(
      `${unmeasurable.length} CloudWatch alarm description(s) are not plain strings, ` +
        `so their length against the ${MAX}-character API limit cannot be checked at synth:\n` +
        unmeasurable.map((a) => `  ${String(a.name)}`).join('\n') +
        '\nBuild the description from plain strings (no tokens or Fn::Join).',
    );
  }

  const tooLong = alarms
    .map((a) => ({
      name: a.name,
      length: typeof a.description === 'string' ? a.description.length : 0,
    }))
    .filter((a) => a.length > MAX);

  if (tooLong.length > 0) {
    const detail = tooLong
      .map((a) => `  ${String(a.name)} — ${a.length} chars`)
      .join('\n');
    throw new Error(
      `${tooLong.length} CloudWatch alarm description(s) exceed the ${MAX}-character ` +
        `API limit and would fail mid-deploy:\n${detail}\n` +
        'Shorten the description(s); the limit is enforced by CloudWatch, not by synth.',
    );
  }
}

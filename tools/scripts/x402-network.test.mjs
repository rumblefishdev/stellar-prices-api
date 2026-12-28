// The network production's paid routes sell on (`x402.network` in
// `infra/envs/production.json`, task 0375). The data is mainnet's, so set to
// testnet they would sell only the sandbox, for USDC that is free.
//
// Run: npx nx test @rumblefish/stellar-prices-api-aws-cdk

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

test('production sells for mainnet USDC', () => {
  const production = JSON.parse(
    readFileSync(
      new URL('../../infra/envs/production.json', import.meta.url),
      'utf8',
    ),
  );
  assert.equal(production.x402.network, 'stellar:pubnet');
});

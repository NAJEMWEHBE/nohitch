import test from 'node:test';
import assert from 'node:assert/strict';
import { scanRepo, scanTextForLeaks } from './privacy-check.mjs';

test('tracked NoHitch repository has zero privacy or secret leaks', () => {
  const res = scanRepo();
  assert.equal(res.ok, true, `Unexpected leaks: ${JSON.stringify(res.violations)}`);
  assert.ok(res.filesScanned > 400);
});

test('known-bad control: catches private IP, local Windows user path, personal email, and API key', () => {
  assert.deepEqual(scanTextForLeaks('host at ' + ['192', '168', '1', '42'].join('.')), ['private-ip']);
  assert.deepEqual(scanTextForLeaks(['C:', 'Users', 'Alice', 'Desktop', 'secret.txt'].join('\\')), ['user-path']);
  assert.deepEqual(scanTextForLeaks('contact ' + ['person', 'example.com'].join('@')), ['personal-email']);
  assert.deepEqual(scanTextForLeaks('token ' + 'ghp_' + '1234567890abcdefghij123456'), ['secret-token']);
});

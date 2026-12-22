import { describe, expect, it } from 'vitest';
import { parseInviteInput } from './invite';
describe('parseInviteInput', () => {
  it('accepts https, deep link and raw code', () => {
    expect(parseInviteInput('https://ttmadethat.shop/invite/5C775A9063A7312C')).toBe('5C775A9063A7312C');
    expect(parseInviteInput('https://ttmadethat.shop/invite/5C775A9063A7312C/?x=1')).toBe('5C775A9063A7312C');
    expect(parseInviteInput('ldchat://invite/5C775A9063A7312C')).toBe('5C775A9063A7312C');
    expect(parseInviteInput('5C775A9063A7312C')).toBe('5C775A9063A7312C');
  });
});

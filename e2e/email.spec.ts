import { expect, test, type Page } from '@playwright/test';
import { PASSWORD } from '../playwright.config';
import { mail, openOffice, problems, sent, signIn, site, type Office } from './helpers';

/**
 * The screens as a person uses them, in this order: each test goes on from what the one before it left, as a site's
 * own set-up does. Every engine starts from nothing: `mailer:own` and the first test see to it.
 */
test.describe.configure({ mode: 'serial' });

let office: Office;
let heard: string[];
/** A name of this engine's own. */
let named: (name: string) => string;

test.beforeAll(async ({ browserName }) => {
    named = (name) => `${name} ${browserName}`;
    office = await openOffice();
    await site('mailer:own');
});

test.afterAll(async () => {
    await office?.close();
});

test.beforeEach(async ({ page, browserName }) => {
    heard = problems(page);
    await signIn(page, `ada-${browserName}@example.test`);
});

test.afterEach(() => {
    expect(heard).toEqual([]);
});

/** What went wrong: a field's place for its problem is an alert too, and empty while there is none. */
const alert = (page: Page) => page.getByRole('alert').filter({ hasText: /./ });
const password = (page: Page) => page.getByLabel('Your password');
/** Says yes to what a page asks by itself while it shows what emails were about. */
const agree = (page: Page) => page.getByRole('dialog').getByRole('button', { name: 'OK' }).click();

async function save(page: Page, button: string) {
    await password(page).fill(PASSWORD);
    await page.getByRole('button', { name: button }).click();
}

/** What the mail server took with `subject`. Mails about a change of the settings go out beside these. */
const taken = (subject: string) => office.mails.filter(({ data }) => data.includes(`Subject: ${subject}\n`));

/** Opens a connection's own page from the list. */
async function open(page: Page, name: string) {
    await page.goto('/admin/email-connections');
    await page.getByRole('link', { name: `Edit ${name}` }).click();
    await expect(page.getByLabel(/^Name/)).toHaveValue(name);
}

/** Chooses on the settings screen, and saves. */
async function settings(page: Page, change: () => Promise<unknown>) {
    await page.goto('/admin/settings/email');
    await change();
    await save(page, 'Save Changes');
    await expect(page.getByRole('status')).toHaveText('Settings saved.');
}

test('mail goes the way it went before anybody chose a connection', async ({ page }) => {
    await page.goto('/admin/email-connections');
    await expect(page.getByText(/went before, through this site's own mailer “outbox”/)).toBeVisible();
    const subject = named('Before');
    await mail(subject);
    expect(sent(subject)).toEqual([expect.objectContaining({ by: 'outbox', to: 'office@example.test' })]);
    await page.goto('/admin/email-log');
    await expect(page.getByRole('link', { name: subject })).toHaveCount(0);
});

test('a connection is added with the fields of the service chosen', async ({ page }) => {
    await page.goto('/admin/email-connections/new');
    const service = page.getByLabel('Service');
    await expect(service.locator('option')).toHaveText([
        '—',
        'Other SMTP',
        'Amazon SES',
        'Resend',
        'SendGrid',
        'Mailgun',
        'Postmark',
        'Brevo',
        'Postbox on the wall',
    ]);
    await service.selectOption({ label: 'Postbox on the wall' });
    await expect(page.getByLabel('SMTP server')).toHaveCount(0);
    await page.getByLabel(/^Its number/).fill('12a');
    await page.getByLabel(/^Its key/).fill('brass');
    await page.getByLabel(/^Name/).fill(named('Wall'));
    await save(page, 'Add Connection');
    await expect(page.getByText('A postbox has a number of up to four digits.')).toBeVisible();
    // Neither a key nor a password comes back with a form that wasn't taken.
    await expect(page.getByLabel(/^Its key/)).toHaveValue('');
    await expect(password(page)).toHaveValue('');
    await page.getByLabel(/^Its number/).fill('12');
    await page.getByLabel(/^Its key/).fill('brass');
    await save(page, 'Add Connection');
    await expect(page.getByRole('status')).toHaveText('Connection added.');

    await page.goto('/admin/email-connections/new');
    await service.selectOption({ label: 'Other SMTP' });
    await page.getByLabel(/^Name/).fill(named('Office'));
    await page.getByLabel(/^SMTP server/).fill('127.0.0.1');
    await page.getByLabel(/^Encryption/).selectOption({ label: 'None (usually port 25)' });
    await page.getByLabel('User name').fill('ada');
    await page.getByLabel('Password', { exact: true }).fill('not-shown-again');
    // Port 25 of this machine isn't the server the site's environment names.
    await save(page, 'Add Connection');
    await expect(page.getByText(/MAILER_HOSTS_INSIDE/).first()).toBeVisible();
    await page.getByLabel('Port').fill('8993');
    await page.getByLabel('Password', { exact: true }).fill('not-shown-again');
    await save(page, 'Add Connection');
    await expect(page.getByRole('status')).toHaveText('Connection added.');
    await open(page, named('Office'));
    await expect(page.getByLabel('Password', { exact: true })).toHaveValue('');
    expect(await page.content()).not.toContain('not-shown-again');
});

test('a test email says how it went, in the words of the server', async ({ page, browserName }) => {
    await open(page, named('Office'));
    const send = page.getByRole('button', { name: 'Send test email' });
    office.signIn = '535 5.7.8 go away';
    await send.click();
    await expect(alert(page)).toContainText('go away');
    office.signIn = '235 come in';
    await send.click();
    await expect(page.getByRole('status')).toContainText(`took the test email for ada-${browserName}@example.test`);
    expect(taken('Test email from Acme Site').at(-1)).toMatchObject({
        user: 'ada',
        to: [`ada-${browserName}@example.test`],
    });
});

test('the main connection and its backup are chosen, and mail goes there at once', async ({ page }) => {
    await page.goto('/admin/settings/email');
    await page.getByLabel('Main connection').selectOption({ label: `${named('Office')} (Other SMTP)` });
    await page.getByRole('button', { name: 'Save Changes' }).click();
    await expect(alert(page)).toHaveText('Type your password to go on.');
    await page.getByLabel('Backup connection').selectOption({ label: `${named('Wall')} (Postbox on the wall)` });
    await page.getByLabel('From name').fill('Acme Books');
    // Another engine's run may have left it on.
    await page.getByLabel('Keep what emails say too').uncheck();
    await save(page, 'Save Changes');
    await expect(page.getByRole('status')).toHaveText('Settings saved.');
    await expect(page.getByText(`Email goes through “${named('Office')}”.`, { exact: false })).toBeVisible();

    const subject = named('Through the office');
    await mail(subject);
    expect(taken(subject)).toHaveLength(1);
    expect(taken(subject)[0]!.data).toContain('Acme Books');
    // The office turns everybody away, and the postbox takes it.
    office.signIn = '535 5.7.8 go away';
    const second = named('Through the wall');
    await mail(second);
    office.signIn = '235 come in';
    expect(sent(second).map((one) => one.by)).toEqual(['postbox 12', 'postbox 12']);

    await page.goto('/admin/email-connections');
    const row = (name: string) => page.locator('tbody tr').filter({ hasText: name });
    await expect(row(named('Office'))).toContainText('Main');
    await expect(row(named('Wall'))).toContainText('Backup');
    // The ones in use aren't deleted from under the site's mail.
    await expect(row(named('Office')).getByRole('button', { name: 'Delete' })).toHaveCount(0);
    await expect(row(named('Wall')).getByRole('button', { name: 'Delete' })).toHaveCount(0);
    await open(page, named('Office'));
    await expect(page.getByRole('button', { name: 'Update Connection' })).toBeVisible();
    await expect(page.getByRole('button', { name: 'Delete' })).toHaveCount(0);
});

test('the log keeps who and whether, and what mails say once that is switched on', async ({ page }) => {
    await page.goto('/admin/email-log');
    await page.getByRole('link', { name: named('Through the wall') }).click();
    await expect(page.getByText('copy@example.test')).toBeVisible();
    await expect(page.locator('iframe')).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Send again' })).toHaveCount(0);

    const keeps = page.getByLabel('Keep what emails say too');
    await settings(page, async () => {
        // It belongs to the log, so it is there while the log is.
        await page.getByLabel('Keep a log of emails').uncheck();
        await expect(keeps).toBeHidden();
        await page.getByLabel('Keep a log of emails').check();
        await keeps.check();
    });
    const subject = named('Autumn list');
    await mail(
        subject,
        '<h1>Autumn</h1><p style="color:#a03000">Twelve new <b>books</b>.</p><script>parent.document.title="taken"</script>' +
            '<img src="https://pictures.example.test/autumn.png"><a href="https://shop.example.test/autumn">Look</a>',
    );
    await page.goto('/admin/email-log');
    await page.getByRole('link', { name: subject }).click();
    // A stranger's page is drawn for whoever asks for it.
    await expect(page.locator('iframe')).toHaveCount(0);
    await page.getByRole('button', { name: 'Show it as a page' }).click();
    const frame = page.frameLocator('iframe');
    await expect(frame.getByRole('heading', { name: 'Autumn' })).toBeVisible();
    await expect(page).not.toHaveTitle(/taken/);
    await page.getByRole('button', { name: 'Show its HTML' }).click();
    await expect(page.getByRole('group', { name: 'The email as HTML' })).toContainText('<p style="color:#a03000">Twelve new <b>books</b>');

    await page.getByRole('button', { name: 'Send again' }).click();
    await agree(page);
    await expect(page.getByRole('status')).toContainText('again');
    const both = taken(subject);
    expect(both).toHaveLength(2);
    expect(both[1]!.to).toEqual(['office@example.test', 'copy@example.test']);
    // The mail's picture wasn't fetched: whoever sent it isn't told that it was read. What the browser says is that it
    // held the frame to that, and to running nothing.
    const said = heard.splice(0);
    expect(said.filter((one) => !/Content.Security.Policy|Refused to|sandboxed/i.test(one))).toEqual([]);
});

test('a private mail keeps neither its subject nor its text', async ({ page }) => {
    const answer = await page.request.post('/door-code', {
        headers: { origin: 'http://127.0.0.1:8991', 'sec-fetch-site': 'same-origin' },
    });
    expect(answer.ok()).toBe(true);
    await page.goto('/admin/email-log');
    const first = page.locator('tbody tr', { hasText: 'Private email' }).first();
    await expect(first).toContainText('guest@example.test');
    await first.getByRole('link', { name: 'Private email' }).click();
    await expect(page.getByText('guest@example.test')).toBeVisible();
    expect(await page.content()).not.toContain('4711');
});

test('the log is searched, and its entries deleted', async ({ page }) => {
    await page.goto('/admin/email-log');
    const rows = page.locator('tbody tr');
    await page.getByRole('searchbox').fill(named('Autumn list'));
    await page.getByRole('button', { name: 'Search Email Log' }).click();
    await expect(rows).toHaveCount(2);
    await rows.first().getByRole('checkbox').check();
    await page.getByLabel('Select bulk action').first().selectOption({ label: 'Delete' });
    await page.getByRole('button', { name: 'Apply' }).first().click();
    await agree(page);
    await expect(rows).toHaveCount(1);
    await page.goto('/admin/email-log');
    await page.getByRole('button', { name: 'Delete all' }).click();
    await agree(page);
    await expect(password(page)).toBeFocused();
    await password(page).fill('not it');
    await page.getByRole('button', { name: 'Confirm' }).click();
    await expect(alert(page)).toContainText("isn't your password");
    await password(page).fill(PASSWORD);
    await page.getByRole('button', { name: 'Confirm' }).click();
    await expect(page.getByText('No emails found.')).toBeVisible();
});

test('nothing leaves the site while "Do not send any email" is on', async ({ page }) => {
    await settings(page, () => page.getByLabel('Do not send any email').check());
    const subject = named('Held back');
    await mail(subject);
    expect(taken(subject)).toEqual([]);
    expect(sent(subject)).toEqual([]);
    await page.goto('/admin/email-connections');
    await expect(alert(page)).toContainText('no email leaves this site');
    await page.goto('/admin/email-log');
    // The notice about the changed settings may have come in after it.
    await expect(page.locator('tbody tr', { hasText: subject })).toContainText('Not sent on purpose');
    await settings(page, () => page.getByLabel('Do not send any email').uncheck());
});

test('whoever reads the log changes nothing in it, and an editor has no part in email', async ({ page, browserName }) => {
    await mail(named('For the clerk'));
    await signIn(page, `cleo-${browserName}@example.test`);
    await page.goto('/admin/email-log');
    await expect(page.getByRole('link', { name: 'Connections' })).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Delete all' })).toHaveCount(0);
    // Who and whether, and not what: subjects are for people who manage users.
    const entry = page.locator('tbody tr', { hasText: 'office@example.test' }).first();
    expect(await page.content()).not.toContain('For the clerk');
    await entry.getByRole('link', { name: /Email \d+/ }).click();
    await expect(page.getByText('copy@example.test')).toBeVisible();
    await expect(page.getByRole('button', { name: /Send again|Delete|Show/ })).toHaveCount(0);
    expect(await page.content()).not.toContain('For the clerk');
    expect((await page.goto('/admin/email-connections'))!.status()).toBe(403);

    await signIn(page, `eve-${browserName}@example.test`);
    await expect(page.getByRole('link', { name: 'Email', exact: true })).toHaveCount(0);
    for (const path of ['/admin/email-connections', '/admin/email-log', '/admin/settings/email']) {
        expect((await page.goto(path))!.status(), path).toBe(403);
    }
});

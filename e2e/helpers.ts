import { execFile } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { createServer, type Server, type Socket } from 'node:net';
import { join } from 'node:path';
import { promisify } from 'node:util';
import { expect, type Locator, type Page } from '@playwright/test';
import { PASSWORD } from '../playwright.config';

const RUN = join(__dirname, '.run');
const OUTBOX = join(RUN, 'storage/app/outbox.jsonl');

export interface Sent {
    by: string;
    to: string;
    from: string;
    subject: string;
    text: string;
}

/** Everything the example site and its postboxes sent with `subject`, the newest last. */
export function sent(subject: string): Sent[] {
    if (!existsSync(OUTBOX)) return [];

    return readFileSync(OUTBOX, 'utf8')
        .split('\n')
        // What stands behind the last newline is still being written.
        .slice(0, -1)
        .map((line) => JSON.parse(line) as Sent)
        .filter((one) => one.subject === subject);
}

/** Runs a command of the example site, with its own settings and none of this shell's, and gives what it said. */
export async function site(...command: string[]): Promise<string> {
    const env = { PATH: process.env.PATH ?? '', HOME: process.env.HOME ?? '' };
    // The tests' mail server is in this process, so nothing here may wait with the whole of it.
    const { stdout } = await promisify(execFile)(readFileSync(join(RUN, 'bin'), 'utf8'), command, { cwd: RUN, env });

    return stdout;
}

/** A mail to the office from a process beside the site, as a worker sends one. */
export const mail = (subject: string, html = `<p>${subject}</p>`) =>
    site('e2e:send', 'office@example.test', subject, html);

export async function signIn(page: Page, email: string) {
    await page.context().clearCookies();
    await page.goto('/admin/login');
    await page.getByLabel('Email Address').fill(email);
    await page.getByLabel('Password', { exact: true }).fill(PASSWORD);
    await page.getByRole('button', { name: 'Log In' }).click();
    await expect(page).not.toHaveURL('/admin/login');
}

/** Every problem the page's policy or a script had, and every request that another site answered. */
export function problems(page: Page): string[] {
    const heard: string[] = [];
    page.on('pageerror', (error) => heard.push(String(error)));
    page.on('console', (message) => {
        if (/Content.Security.Policy|Refused to/i.test(message.text())) heard.push(message.text());
    });
    page.on('requestfinished', (request) => {
        if (!/^(http:\/\/127\.0\.0\.1:8991\/|data:|blob:|about:)/.test(request.url())) heard.push(request.url());
    });

    return heard;
}

/** The message at the top of the page. */
export const notice = (page: Page) => page.getByRole('alert').or(page.getByRole('status'));

/** The row of a list that names `title`. */
export const row = (page: Page, title: string): Locator =>
    page.locator('tbody tr').filter({ has: page.getByRole('link', { name: title, exact: true }) });

/** What a mail server was told, and what it says. */
export interface Office {
    mails: { from: string; to: string[]; data: string; user: string }[];
    /** What it answers the sign-in with. */
    signIn: string;
    close(): Promise<void>;
}

/** A mail server on 127.0.0.1:8993, the one the site's environment names as its own. */
export async function openOffice(): Promise<Office> {
    const office: Office = { mails: [], signIn: '235 come in', close: async () => {} };
    const open = new Set<Socket>();
    const server: Server = createServer((socket) => {
        open.add(socket);
        socket.on('close', () => open.delete(socket)).on('error', () => socket.destroy());
        let mail = { from: '', to: [] as string[], data: '', user: '' };
        let reading = false;
        let held = '';
        const say = (line: string) => socket.write(`${line}\r\n`);
        say('220 office ready');
        socket.on('data', (bytes) => {
            held += bytes.toString('utf8');
            for (let end = held.indexOf('\r\n'); end >= 0; end = held.indexOf('\r\n')) {
                const line = held.slice(0, end);
                held = held.slice(end + 2);
                if (reading) {
                    if (line !== '.') {
                        mail.data += `${line}\n`;
                        continue;
                    }
                    reading = false;
                    office.mails.push(mail);
                    mail = { ...mail, from: '', to: [], data: '' };
                    say('250 kept as office-1');
                } else if (/^EHLO/i.test(line)) {
                    say('250-office');
                    say('250 AUTH PLAIN LOGIN');
                } else if (/^AUTH PLAIN /i.test(line)) {
                    mail.user = Buffer.from(line.slice(11), 'base64').toString('utf8').split('\0')[1] ?? '';
                    say(office.signIn);
                } else if (/^MAIL FROM:/i.test(line)) {
                    mail.from = line;
                    say('250 ok');
                } else if (/^RCPT TO:/i.test(line)) {
                    mail.to.push(/<(.*)>/.exec(line)?.[1] ?? '');
                    say('250 ok');
                } else if (/^DATA/i.test(line)) {
                    reading = true;
                    say('354 go on');
                } else if (/^QUIT/i.test(line)) {
                    say('221 bye');
                    socket.end();
                } else {
                    say('250 ok');
                }
            }
        });
    });
    await new Promise<void>((resolve, reject) => {
        server.once('error', reject).listen(8993, '127.0.0.1', resolve);
    });
    office.close = () =>
        new Promise((resolve) => {
            for (const socket of open) socket.destroy();
            server.close(() => resolve());
        });

    return office;
}

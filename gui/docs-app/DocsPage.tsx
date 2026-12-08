import './docs.css'
import { Link, usePathname } from 'one'
import { Markdown } from 'one/markdown'
import { useEffect, useRef, useState } from 'react'
import logo from '../assets/ios.xcassets/TeamMachineLogo.imageset/logo-tm.png?url'
import heroLogo from './hero/tm-logo.webp?url'
import {
  CLAUDE_PATH,
  GEMINI_PATH,
  GROK_PATH,
  META_PATH,
  OPENAI_PATH,
  OPENCODE_PATH,
  PI_PATH,
} from '../interface/tm/modelLogoData'
import { AdeHeroShowcase } from './AdeHeroShowcase'
import tile1ScaleImg from './bento/tile1-scale.webp?url'
import tile4MachinesImg from './bento/tile4-machines.webp?url'
import tile6HandoffImg from './bento/tile6-handoff.webp?url'
import tile8WorktreesImg from './bento/tile8-worktrees.webp?url'
import tile11CloudflareImg from './bento/tile11-cloudflare.webp?url'
import type { DocPage, DocsShell, NavSection } from './content'

function Nav({ nav, current }: { nav: NavSection[]; current: string }) {
  return (
    <nav className="docs-nav" aria-label="Docs">
      {nav.map((section) => {
        const links = (
          <ul>
            {section.items.map((item) => (
              <li key={item.href}>
                <Link
                  href={item.href}
                  className="docs-nav-link"
                  aria-current={item.href === current ? 'page' : undefined}
                >
                  {item.title}
                </Link>
              </li>
            ))}
          </ul>
        )
        if (section.items.length > 12) {
          return (
            <details
              key={section.title}
              className="docs-nav-section"
              open={section.items.some((item) => item.href === current)}
            >
              <summary className="docs-nav-heading">
                {section.title}
                <span className="docs-nav-count">{section.items.length}</span>
              </summary>
              {links}
            </details>
          )
        }
        return (
          <div key={section.title} className="docs-nav-section">
            {section.title ? <div className="docs-nav-heading">{section.title}</div> : null}
            {links}
          </div>
        )
      })}
    </nav>
  )
}

function useMenu() {
  const pathname = usePathname()
  const [menuOpen, setMenuOpen] = useState(false)
  useEffect(() => setMenuOpen(false), [pathname])
  return [menuOpen, setMenuOpen] as const
}

function Header({
  shell,
  current,
  home = false,
  menuOpen,
  setMenuOpen,
}: {
  shell: DocsShell
  current: string
  home?: boolean
  menuOpen: boolean
  setMenuOpen: (update: (open: boolean) => boolean) => void
}) {
  const sectionOf = (href: string) =>
    shell.nav.find((section) => section.items.some((item) => item.href === href))
  const currentSection = sectionOf(current)
  return (
    <header className="docs-header">
      <div className="docs-header-inner">
        {home ? null : (
          <Link href="/" className="docs-brand" aria-label="Team Machine">
            <img src={logo} alt="" className="docs-brand-logo" />
          </Link>
        )}
        <nav className="docs-header-links" aria-label="Sections">
          {shell.links.map((link) => (
            <Link
              key={link.href}
              href={link.href}
              className="docs-header-link"
              data-mobile={link.mobile || undefined}
              aria-current={currentSection && sectionOf(link.href) === currentSection ? 'true' : undefined}
            >
              {link.title}
            </Link>
          ))}
        </nav>
        <button
          type="button"
          className="docs-menu-button"
          aria-label={menuOpen ? 'Close menu' : 'Open menu'}
          aria-expanded={menuOpen}
          aria-controls="docs-sidebar"
          onClick={() => setMenuOpen((open) => !open)}
        >
          <svg width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" aria-hidden="true">
            <path d={menuOpen ? 'M6 6l12 12M18 6 6 18' : 'M3 6h18M3 12h18M3 18h18'} />
          </svg>
        </button>
      </div>
    </header>
  )
}

const FX_PATH = 'M13.5 2L5 13.5h6.2L10.5 22 19 10.5h-6.2L13.5 2z'

const HARNESSES: readonly { name: string; path: string }[] = [
  { name: 'Claude Code', path: CLAUDE_PATH },
  { name: 'Codex', path: OPENAI_PATH },
  { name: 'OpenCode', path: OPENCODE_PATH },
  { name: 'Pi', path: PI_PATH },
  { name: 'Antigravity', path: GEMINI_PATH },
  { name: 'Grok Build', path: GROK_PATH },
  { name: 'Muse Code', path: META_PATH },
  { name: 'fx', path: FX_PATH },
]

const INSTALL_CMD = 'curl -fsSL https://teammachine.sh | sh'
const APP_STORE_URL = 'https://apps.apple.com/app/team-machine/id6778793243'
const MAC_DOWNLOAD_URL = '/downloads/TeamMachine.dmg'
const HOME_DESCRIPTION =
  'The ADE designed for speed and scale. Native apps, local first sync, easy self-hosting, 100% private and open-source.'

export function HomePage({ shell, prompt }: { shell: DocsShell; prompt: string }) {
  const [menuOpen, setMenuOpen] = useMenu()
  const [copiedCmd, setCopiedCmd] = useState(false)
  const [copiedPrompt, setCopiedPrompt] = useState(false)
  const cmdTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const promptTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)

  useEffect(() => {
    return () => {
      if (cmdTimerRef.current) clearTimeout(cmdTimerRef.current)
      if (promptTimerRef.current) clearTimeout(promptTimerRef.current)
    }
  }, [])

  const copyInstall = () => {
    if (typeof navigator !== 'undefined' && navigator.clipboard) {
      void navigator.clipboard
        .writeText(INSTALL_CMD)
        .then(() => {
          setCopiedCmd(true)
          if (cmdTimerRef.current) clearTimeout(cmdTimerRef.current)
          cmdTimerRef.current = setTimeout(() => setCopiedCmd(false), 1800)
        })
        .catch(() => {})
    }
  }

  const copyAgentPrompt = () => {
    if (typeof navigator !== 'undefined' && navigator.clipboard) {
      void navigator.clipboard
        .writeText(prompt)
        .then(() => {
          setCopiedPrompt(true)
          if (promptTimerRef.current) clearTimeout(promptTimerRef.current)
          promptTimerRef.current = setTimeout(() => setCopiedPrompt(false), 2200)
        })
        .catch(() => {})
    }
  }

  return (
    <div className="docs-root docs-home" data-menu-open={menuOpen || undefined}>
      <div className="home-grain" aria-hidden="true" />
      <title>Team Machine - The ADE designed for speed and scale.</title>
      <meta name="description" content={HOME_DESCRIPTION} />
      <meta property="og:title" content="Team Machine - The ADE designed for speed and scale." />
      <meta property="og:description" content={HOME_DESCRIPTION} />
      <Header shell={shell} current="/" home menuOpen={menuOpen} setMenuOpen={setMenuOpen} />
      <aside id="docs-sidebar" className="docs-sidebar">
        <Nav nav={shell.nav} current="/" />
      </aside>
      <main className="home-main">
        <section className="docs-hero ade-hero">
          <div className="home-hero-inner">
            <div className="ade-hero-logo-wrap">
              <img src={heroLogo} alt="Team Machine" className="docs-hero-logo" />
              <span className="ade-beta-badge">Beta</span>
            </div>
            <p className="docs-hero-tagline">
              <strong>The ADE designed for speed and scale.</strong>{' '}
              Native apps, local first sync, easy self-hosting, 100% private and open-source.
            </p>
            <div className="ade-hero-actions">
              <button
                type="button"
                className={copiedPrompt ? 'ade-btn ade-btn-primary ade-btn-copied' : 'ade-btn ade-btn-primary'}
                onClick={copyAgentPrompt}
              >
                <span className="ade-btn-swap">
                  <span aria-hidden={copiedPrompt || undefined}>Agent setup</span>
                  <span aria-hidden={!copiedPrompt || undefined}>
                    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.4" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                      <polyline points="20 6 9 17 4 12" />
                    </svg>
                    Copied
                  </span>
                </span>
              </button>
              <div className="ade-btn-store" role="group" aria-label="Download Team Machine">
                <a href={MAC_DOWNLOAD_URL} className="ade-btn" aria-label="Download for Mac" title="Apple silicon, macOS 27 or later">
                  Mac
                </a>
                <a href={APP_STORE_URL} className="ade-btn" aria-label="Download for iOS on the App Store">
                  iOS
                </a>
              </div>
              <div className="ade-install-box">
                <code className="ade-install-code">{INSTALL_CMD}</code>
                <button
                  type="button"
                  className="ade-copy-icon-btn"
                  aria-label={copiedCmd ? 'Install command copied' : 'Copy install command'}
                  title={copiedCmd ? 'Copied' : 'Copy install command'}
                  onClick={copyInstall}
                >
                  {copiedCmd ? (
                    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                      <polyline points="20 6 9 17 4 12" />
                    </svg>
                  ) : (
                    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                      <rect x="9" y="9" width="13" height="13" rx="2" />
                      <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" />
                    </svg>
                  )}
                </button>
              </div>
            </div>
            <p className={copiedPrompt ? 'ade-copy-hint ade-copy-hint-on' : 'ade-copy-hint'} aria-live="polite">
              Paste the setup prompt into Claude Code, Codex, OpenCode or Pi.
            </p>
            <ul className="ade-harness-strip" aria-label="Supported coding agent providers">
              {HARNESSES.map(({ name, path }) => (
                <li key={name}>
                  <svg width="13" height="13" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
                    <path d={path} />
                  </svg>
                  <span>{name}</span>
                </li>
              ))}
            </ul>
          </div>
          <AdeHeroShowcase />
        </section>

        <section className="home-grid" aria-label="Capabilities">
          <article className="home-tile home-tile-7 home-tile-glow">
            <div className="home-tile-vessel" aria-hidden="true" />
            <div className="home-tile-columns">
              <div className="home-tile-copy home-tile-copy-spread">
                <div>
                  <h2>Native apps that stay fast</h2>
                  <p>
                    Switch between dozens of live chats without a stutter. Transcripts, diffs and
                    terminals render natively, so the laptop you type on stays fast.
                  </p>
                </div>
                <div className="home-tile-art home-tile-art-hero" aria-hidden="true">
                  <img src={tile1ScaleImg} alt="" width={1200} height={676} decoding="async" />
                </div>
              </div>
              <dl className="home-specs">
                <div>
                  <dt>Works with eight coding agents</dt>
                  <dd>Team Machine runs each agent's own CLI, so its terminal, hooks and subscription work as usual.</dd>
                </div>
                <div>
                  <dt>Review and commit from the diff</dt>
                  <dd>See uncommitted edits, a whole branch or a single turn beside the chat. Ask the agent about a hunk, then commit, push or open a PR in one click.</dd>
                </div>
                <div>
                  <dt>Split View and built-in terminals</dt>
                  <dd>Put two chats side by side, or dock a Ghostty or VTE terminal, a live diff or a local dev preview. <kbd className="home-kbd">Cmd+K</kbd> opens the Command Palette.</dd>
                </div>
              </dl>
            </div>
          </article>

          <article className="home-tile home-tile-5">
            <div className="home-tile-copy">
              <h2>Use all your subscriptions</h2>
              <p>
                Pool Claude, Codex, Gemini and Grok logins across your machines. Automatic launches
                pick the account with the most 5-hour and weekly headroom. A session you start
                yourself is never blocked.
              </p>
            </div>
            <div className="home-ex home-ex-stack" aria-hidden="true">
              <div className="home-ex-card home-ex-row">
                <i className="home-dot home-dot-warm" />
                <span className="home-ex-label">Gemini Personal</span>
                <span className="home-ex-badge">
                  <svg width={11} height={11} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={2} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                    <path d="M20 6 9 17l-5-5" />
                  </svg>
                  Picked, 96%
                </span>
              </div>
              <div className="home-ex-card home-ex-row">
                <i className="home-dot home-dot-cool" />
                <span className="home-ex-label">Claude OSS</span>
                <span className="tok-sub">84% left</span>
              </div>
              <div className="home-ex-card home-ex-row">
                <i className="home-dot home-dot-muted" />
                <span className="home-ex-label">Codex Work</span>
                <span className="tok-flag">62% left</span>
              </div>
            </div>
          </article>

          <article className="home-tile home-tile-6">
            <div className="home-tile-copy">
              <h2>Runs on one laptop or a whole fleet</h2>
              <p>
                Run two chats on your MacBook, or spread dozens across spare Macs and Linux builders
                by live CPU, memory and disk. Offline machines catch up on queued events and mail
                when they reconnect.
              </p>
            </div>
            <div className="home-tile-art" aria-hidden="true">
              <img src={tile4MachinesImg} alt="" width={1200} height={676} decoding="async" />
            </div>
          </article>

          <article className="home-tile home-tile-6">
            <div className="home-tile-copy">
              <h2>Switch models or machines mid-task</h2>
              <p>
                Move an idle session (and its child workers) to another machine with its Git
                worktree, uncommitted edits and warm prompt cache intact. Or hand a task to another
                model and resume the earlier provider's native thread when you switch back.
              </p>
            </div>
            <div className="home-tile-art" aria-hidden="true">
              <img src={tile6HandoffImg} alt="" width={1200} height={676} decoding="async" />
            </div>
          </article>

          <article className="home-tile home-tile-4">
            <div className="home-tile-copy">
              <h2>Remote shell execution</h2>
              <p>
                Keep an agent, its login and your editor context on your Mac while compiles and
                tests run on a fast Linux builder against a synced worktree. Switch a live session's
                shell host mid-run with <code>tm session shell</code>.
              </p>
            </div>
            <div className="home-ex" aria-hidden="true">
              <div className="home-ex-card home-ex-term">
                <div className="home-ex-dots"><i /><i /><i /></div>
                <pre>
                  <span className="tok-p">$ </span><span className="tok-cmd">tm run</span> <span className="tok-sub">--execution-target</span> linux{'\n'}
                  <span className="tok-dim">agent  </span><span className="tok-accent">macbook-pro</span> <span className="tok-dim">(local)</span>{'\n'}
                  <span className="tok-dim">shell  </span><span className="tok-ok">linux-builder</span> <span className="tok-dim">(synced)</span>{'\n'}
                  <span className="tok-p">$ </span><span className="tok-cmd">tm session shell</span> <span className="tok-sub">local</span>
                </pre>
              </div>
            </div>
          </article>

          <article className="home-tile home-tile-4">
            <div className="home-tile-copy">
              <h2>Heavy builds and quiet profiling</h2>
              <p>
                Heavy windows queue parallel compiles so your laptop stays responsive. Quiet windows
                drain builds and pause background noise when you need a clean machine for benchmarks
                or frame captures.
              </p>
            </div>
            <div className="home-ex home-ex-stack" aria-hidden="true">
              <div className="home-ex-card home-ex-row">
                <i className="home-dot home-dot-warm" />
                <span className="home-ex-label">quiet · bench</span>
                <span className="home-ex-badge">Exclusive, 42s</span>
              </div>
              <div className="home-ex-card home-ex-row">
                <i className="home-dot home-dot-cool" />
                <span className="home-ex-label">heavy · cargo test</span>
                <span className="tok-sub">Queued</span>
              </div>
              <div className="home-ex-card home-ex-row">
                <i className="home-dot home-dot-muted" />
                <span className="home-ex-label">maintenance</span>
                <span className="tok-dim">Paused</span>
              </div>
            </div>
          </article>

          <article className="home-tile home-tile-4">
            <div className="home-tile-copy">
              <h2>Stay in your chat on iPhone</h2>
              <p>
                Another session's update or terminal pops up in a floating PiP card while the docked
                bottom sheet stays under your chat. Check another chat, machine load or account
                headroom, reply, and jump right back in a few taps.
              </p>
            </div>
            <div className="home-ex home-ex-stack" aria-hidden="true">
              <div className="home-ex-card home-ex-row">
                <i className="home-dot home-dot-warm" />
                <span className="home-ex-label">PiP · api-sync</span>
                <span className="home-ex-badge">Needs reply</span>
              </div>
              <div className="home-ex-card home-ex-row">
                <i className="home-dot home-dot-cool" />
                <span className="home-ex-label">Sheet · studio-64</span>
                <span className="tok-sub">68% idle</span>
              </div>
              <div className="home-ex-card home-ex-row">
                <i className="home-dot home-dot-muted" />
                <span className="home-ex-label">Chat · ios-feed</span>
                <span className="tok-ok">Draft kept</span>
              </div>
            </div>
          </article>

          <article className="home-tile home-tile-4">
            <div className="home-tile-copy">
              <h2>A worktree for every agent</h2>
              <p>
                Each background agent works in its own Git worktree, with your <code>.env</code>{' '}
                files copied in. Checked commits land cleanly on <code>main</code>, and a recovery
                snapshot saves uncommitted work before a worktree is cleaned up.
              </p>
            </div>
            <div className="home-tile-art" aria-hidden="true">
              <img src={tile8WorktreesImg} alt="" width={1200} height={676} decoding="async" />
            </div>
          </article>

          <article className="home-tile home-tile-4">
            <div className="home-tile-copy">
              <h2>Trace any line to its session</h2>
              <p>
                Find the exact session, model, prompt and task that wrote any commit or line of
                code. Searching every transcript takes milliseconds.
              </p>
            </div>
            <div className="home-ex home-ex-overlap" aria-hidden="true">
              <div className="home-ex-card home-ex-tree">
                <span className="tok-dim">42</span>  <span className="tok-cmd">setCookie</span>(res, {'{'} domain {'}'}){'\n'}
                <span className="tok-p">$ </span><span className="tok-cmd">tm git why</span> <span className="tok-sub">line</span> auth.ts:42
              </div>
              <div className="home-ex-card home-ex-meta">
                <div className="home-ex-meta-row"><span className="tok-dim">Session</span><span>api-sync, Codex</span></div>
                <div className="home-ex-meta-row"><span className="tok-dim">Task</span><span>Sign-in flow</span></div>
                <div className="home-ex-meta-row"><span className="tok-dim">Prompt</span><span className="tok-ok">Fix the login loop</span></div>
              </div>
            </div>
          </article>

          <article className="home-tile home-tile-4">
            <div className="home-tile-copy">
              <h2>Drop-in config in one folder</h2>
              <p>
                Everything lives in <code>~/.team-machine/config/</code> with nothing to register.
                Drop a TypeScript file in <code>rules/</code>, <code>schedules/</code>,{' '}
                <code>events/</code> or <code>scripts/</code> to customize placement, guardrails or
                automations, synced across machines by Git.
              </p>
            </div>
            <div className="home-ex" aria-hidden="true">
              <div className="home-ex-card home-ex-term">
                <div className="home-ex-dots"><i /><i /><i /></div>
                <pre>
                  <span className="tok-p">$ </span><span className="tok-cmd">git</span> <span className="tok-sub">push --force</span> origin main{'\n'}
                  <span className="tok-flag">✕ blocked</span> <span className="tok-dim">pull and merge first</span>{'\n'}
                  <span className="tok-p">$ </span><span className="tok-cmd">rm</span> <span className="tok-sub">-rf</span> ~{'\n'}
                  <span className="tok-flag">✕ blocked</span> <span className="tok-dim">name the directory you mean</span>
                </pre>
              </div>
              <div className="home-ex-icons">
                {HARNESSES.filter(({ name }) => ['Claude Code', 'Codex', 'Antigravity'].includes(name)).map(({ name, path }) => (
                  <span key={name} className="home-ex-icon" title={name}>
                    <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d={path} /></svg>
                  </span>
                ))}
              </div>
            </div>
          </article>

          <article className="home-tile home-tile-5">
            <div className="home-tile-copy">
              <h2>Run a team of agents on one project</h2>
              <p>
                Split a project into dependent tasks and set a slot limit. Workers claim ready work
                without stepping on each other and record progress on the task instead of chatting.{' '}
                <code>tm wait</code> wakes the lead when work settles, at zero token cost.
              </p>
            </div>
            <div className="home-ex home-ex-branch" aria-hidden="true">
              <span className="home-ex-card home-ex-hub">App lane</span>
              <svg className="home-ex-lines" viewBox="0 0 34 100" preserveAspectRatio="none" fill="none" stroke="currentColor" strokeWidth={1.2} aria-hidden="true">
                <path d="M0 50 C 18 50, 16 12.5, 34 12.5" />
                <path d="M0 50 C 18 50, 16 37.5, 34 37.5" />
                <path d="M0 50 C 18 50, 16 62.5, 34 62.5" />
                <path d="M0 50 C 18 50, 16 87.5, 34 87.5" />
              </svg>
              <div className="home-ex">
                <div className="home-ex-card home-ex-row"><i className="home-dot home-dot-warm" /><span className="home-ex-label">API sync</span><span className="tok-ok">Running</span></div>
                <div className="home-ex-card home-ex-row"><i className="home-dot home-dot-warm" /><span className="home-ex-label">iOS feed</span><span className="tok-ok">Running</span></div>
                <div className="home-ex-card home-ex-row"><i className="home-dot home-dot-cool" /><span className="home-ex-label">Build speed</span><span className="tok-accent">Starts next</span></div>
                <div className="home-ex-card home-ex-row"><i className="home-dot home-dot-muted" /><span className="home-ex-label">Cache sweep</span><span className="tok-dim">Queued</span></div>
              </div>
            </div>
          </article>

          <article className="home-tile home-tile-7 home-tile-surface">
            <div className="home-tile-vessel home-tile-vessel-cool" aria-hidden="true" />
            <div className="home-tile-columns">
              <div className="home-tile-copy home-tile-copy-spread">
                <div>
                  <h2>It all runs on your machines</h2>
                  <p>
                    One <code>tm</code> binary runs the daemon, SQLite sync engine and web app on your own machines. There is no hosted server and no sign-up. Away from home
                    you reach your fleet over your own Cloudflare account, end-to-end encrypted.
                  </p>
                </div>
                <div className="home-tile-art" aria-hidden="true">
                  <img src={tile11CloudflareImg} alt="" width={1200} height={676} decoding="async" />
                </div>
              </div>
              <dl className="home-specs">
                <div>
                  <dt>One binary runs it all</dt>
                  <dd>The daemon, live SQLite sync and web app ship inside <code>tm</code>. It is bound to localhost until you turn on remote access.</dd>
                </div>
                <div>
                  <dt>Encrypted remote access</dt>
                  <dd>History and commands are encrypted end-to-end before leaving your disks, so Cloudflare cannot read them.</dd>
                </div>
                <div>
                  <dt>Interactive shares and approvals</dt>
                  <dd>Review screenshots, proxied localhost previews and one-tap approval cards on Mac, web or iPhone, plus voice dictation, Face ID secrets and Slack or Telegram bridges.</dd>
                </div>
              </dl>
            </div>
          </article>
        </section>

        <section className="ade-platforms" aria-label="Platforms">
          <div className="ade-platforms-head">
            <h2>Where it runs</h2>
          </div>
          <div className="ade-platform-grid">
            <div className="ade-platform-card">
              <h3>macOS</h3>
              <p>AppKit with Liquid Glass, built-in Ghostty terminals, screen sharing, Split View and themes. Requires macOS 27 on Apple silicon.</p>
            </div>
            <div className="ade-platform-card">
              <h3>Linux</h3>
              <p>GTK4 and Wayland with VTE terminals, system keyring and Split View.</p>
            </div>
            <div className="ade-platform-card">
              <h3>Web and iOS</h3>
              <p>A browser app served by every daemon, plus native iOS with Liquid Glass PiP cards, voice dictation and tactile skins.</p>
            </div>
            <div className="ade-platform-card">
              <h3>Headless CLI</h3>
              <p>Supervise agents on Linux builders, CI runners and remote Macs with one shell installer or Docker image.</p>
            </div>
          </div>
        </section>

        <section className="ade-support" aria-label="Open source and support">
          <div className="ade-support-card">
            <div className="ade-support-col">
              <h2>Free and open source</h2>
              <p>
                All eight coding agents, multi-account routing, multi-machine placement, worktrees,
                task slots and self-hosted remote sync are free.
              </p>
              <div className="home-tile-links">
                <Link href="/getting-started/install" className="home-link-primary">
                  Install guide
                </Link>
                <a href="https://github.com/onejs/team-machine" className="home-link-muted">
                  GitHub
                </a>
              </div>
            </div>
            <div className="ade-support-col ade-support-col-right">
              <h2>Support the project</h2>
              <p>
                Supporters on iPhone get the Hardware, Retro Timeline and Y2K skins, custom app
                icons and priority bug reports.
              </p>
              <div className="home-tile-links">
                <a href={APP_STORE_URL} className="home-link-primary">
                  Support on iPhone
                </a>
                <a href="https://github.com/sponsors/natew" className="home-link-muted">
                  GitHub Sponsors
                </a>
              </div>
            </div>
          </div>
        </section>

        <footer className="home-footer">
          <div className="home-footer-inner">
            <span className="home-footer-brand">Team Machine</span>
            <nav className="home-footer-links" aria-label="Footer">
              <Link href="/overview">Overview</Link>
              <Link href="/getting-started/install">Install</Link>
              <Link href="/concepts/sessions">Concepts</Link>
              <Link href="/reference/cli">CLI</Link>
              <Link href="/privacy">Privacy</Link>
              <a href="https://github.com/onejs/team-machine">GitHub</a>
            </nav>
          </div>
        </footer>
      </main>
    </div>
  )
}

export function DocsPage({ page }: { page: DocPage | null }) {
  const [menuOpen, setMenuOpen] = useMenu()

  if (!page) {
    return (
      <main className="docs-missing">
        <title>Not found - Team Machine</title>
        <h1>Page not found</h1>
        <Link href="/">Back to the docs</Link>
      </main>
    )
  }

  return (
    <div className="docs-root" data-menu-open={menuOpen || undefined}>
      <title>{`${page.title} - Team Machine`}</title>
      <meta property="og:title" content={`${page.title} - Team Machine`} />
      {page.description ? (
        <>
          <meta name="description" content={page.description} />
          <meta property="og:description" content={page.description} />
        </>
      ) : null}
      <Header shell={page} current={page.href} menuOpen={menuOpen} setMenuOpen={setMenuOpen} />
      <div className="docs-body">
        <aside id="docs-sidebar" className="docs-sidebar">
          <Nav nav={page.nav} current={page.href} />
        </aside>
        <main className="docs-main">
          <article className="docs-article">
            <h1 className="docs-title">{page.title}</h1>
            {page.description ? <p className="docs-lead">{page.description}</p> : null}
            <Markdown source={page.body} />
          </article>
          {page.previous || page.next ? (
            <nav className="docs-pager" aria-label="Pages">
              {page.previous ? (
                <Link href={page.previous.href} className="docs-pager-link">
                  <span>Previous</span>
                  {page.previous.title}
                </Link>
              ) : (
                <span />
              )}
              {page.next ? (
                <Link href={page.next.href} className="docs-pager-link docs-pager-next">
                  <span>Next</span>
                  {page.next.title}
                </Link>
              ) : null}
            </nav>
          ) : null}
        </main>
        {page.headings.length > 1 ? (
          <aside className="docs-toc" aria-label="On this page">
            <div className="docs-toc-heading">On this page</div>
            <ul>
              {page.headings.map((heading) => (
                <li key={heading.id} data-depth={heading.depth}>
                  <a href={`#${heading.id}`}>{heading.text}</a>
                </li>
              ))}
            </ul>
          </aside>
        ) : null}
      </div>
    </div>
  )
}

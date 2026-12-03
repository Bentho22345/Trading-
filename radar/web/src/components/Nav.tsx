'use client';
import Link from 'next/link';
import { usePathname, useRouter } from 'next/navigation';
import { useEffect, useState } from 'react';
import { useConnected } from '@/lib/live';
import { useTheme } from '@/lib/theme';
import { Icon } from './Icon';
import { AnimatePresence, motion } from './motion';

export const LINKS = [
  { href: '/', label: 'Copy', key: 'c', icon: 'rocket' },
  { href: '/brains', label: 'Brains', key: 'b', icon: 'bolt' },
  { href: '/connectors', label: 'Connectors', key: 'k', icon: 'plug' },
  { href: '/settings', label: 'Settings', key: 's', icon: 'settings' },
  { href: '/health', label: 'Health', key: 'h', icon: 'health' },
];

export function Nav() {
  const path = usePathname();
  const router = useRouter();
  const live = useConnected();
  const [mobile, setMobile] = useState(false);
  const [authed, setAuthed] = useState(false);
  const [user, setUser] = useState<any>(null);
  const [scrolled, setScrolled] = useState(false);
  const [theme, setTheme] = useTheme();

  useEffect(() => {
    fetch('/api/session').then((r) => r.json()).then((s) => { setAuthed(s.auth_required && s.authed); setUser(s.user || null); }).catch(() => {});
    const onKey = (e: KeyboardEvent) => {
      const tag = (e.target as HTMLElement)?.tagName;
      if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || e.metaKey || e.ctrlKey || e.altKey) return;
      const l = LINKS.find((x) => x.key === e.key);
      if (l) router.push(l.href);
    };
    const onScroll = () => setScrolled(window.scrollY > 8);
    window.addEventListener('keydown', onKey);
    window.addEventListener('scroll', onScroll, { passive: true });
    return () => { window.removeEventListener('keydown', onKey); window.removeEventListener('scroll', onScroll); };
  }, [router]);
  useEffect(() => { setMobile(false); }, [path]);

  if (['/login', '/signup', '/verify', '/reset'].includes(path)) return null;
  const active = (href: string) => (href === '/' ? path === '/' : path.startsWith(href));

  return (
    <>
      <header className={`sticky top-0 z-40 transition-colors duration-300 ${scrolled ? 'border-b border-white/[0.06] bg-black/80 backdrop-blur-xl' : 'bg-transparent'}`}>
        <div className="mx-auto flex max-w-[1920px] items-center gap-6 px-4 py-3 md:px-6">
          <Link href="/" className="flex items-center gap-2">
            <span className="relative flex h-7 w-7 items-center justify-center">
              <span className="absolute inset-0 rounded-full border-2 border-white/90" />
              <span className="absolute inset-[5px] rounded-full bg-accent shadow-[0_0_14px_var(--color-accent)]" />
            </span>
            <span className="display text-[22px] tracking-wide">Radar</span>
          </Link>
          <nav className="hidden items-center gap-0.5 md:flex">
            {LINKS.map((l) => (
              <Link key={l.href} href={l.href} className={`relative whitespace-nowrap px-3 py-2 text-[12px] font-semibold uppercase tracking-[0.14em] transition-colors ${active(l.href) ? 'text-white' : 'text-white/50 hover:text-white'}`}>
                {l.label}
                {active(l.href) && <motion.span layoutId="nav-underline" className="absolute inset-x-3 -bottom-[3px] h-[2px] rounded-full bg-accent shadow-[0_0_10px_var(--color-accent)]" transition={{ type: 'spring', stiffness: 500, damping: 40 }} />}
              </Link>
            ))}
          </nav>
          <div className="ml-auto flex items-center gap-2">
            <button onClick={() => setTheme(theme === 'dark' ? 'light' : 'dark')} aria-label={`Switch to ${theme === 'dark' ? 'light' : 'dark'} theme`}
              title={`${theme === 'dark' ? 'Light' : 'Dark'} theme`}
              className="relative flex h-8 w-8 items-center justify-center overflow-hidden rounded-full border border-white/15 text-white/70 transition hover:border-white/40 hover:text-white">
              <AnimatePresence mode="wait" initial={false}>
                <motion.span key={theme} initial={{ y: 14, rotate: -90, opacity: 0 }} animate={{ y: 0, rotate: 0, opacity: 1 }} exit={{ y: -14, rotate: 90, opacity: 0 }}
                  transition={{ duration: 0.25 }}><Icon name={theme === 'dark' ? 'moon' : 'sun'} size={15} /></motion.span>
              </AnimatePresence>
            </button>
            <span className={`hidden items-center gap-1.5 rounded-full px-2.5 py-1 text-[10px] font-bold uppercase tracking-[0.16em] sm:flex ${live ? 'text-up' : 'text-down'}`} title="Live socket">
              <span className={`h-1.5 w-1.5 rounded-full ${live ? 'live-dot bg-up' : 'bg-down'}`} />{live ? 'Live' : 'Offline'}
            </span>
            {authed ? (
              <Link href="/account" title={user?.email || 'Account'} className="hidden h-8 w-8 items-center justify-center rounded-full bg-accent text-[13px] font-extrabold uppercase text-white shadow-[0_0_14px_-2px_var(--color-accent)] md:flex">
                {(user?.name || user?.email || 'R')[0]}
              </Link>
            ) : (
              <Link href="/signup" className="hidden text-[11px] font-semibold uppercase tracking-[0.14em] text-white/55 hover:text-white md:block">Create account</Link>
            )}
            <button onClick={() => setMobile(true)} className="rounded-full p-2 text-white md:hidden" aria-label="Menu"><Icon name="menu" size={20} /></button>
          </div>
        </div>
      </header>

      <AnimatePresence>
        {mobile && (
          <motion.div className="fixed inset-0 z-50 overflow-y-auto bg-black px-6 py-5" initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0 }}>
            <div className="mb-8 flex items-center justify-between">
              <span className="display text-2xl">Radar</span>
              <button onClick={() => setMobile(false)} className="rounded-full p-2" aria-label="Close"><Icon name="x" size={22} /></button>
            </div>
            <motion.ul initial="h" animate="s" variants={{ s: { transition: { staggerChildren: 0.035 } } }} className="space-y-1">
              {LINKS.map((l) => (
                <motion.li key={l.href} variants={{ h: { opacity: 0, y: 14 }, s: { opacity: 1, y: 0 } }}>
                  <Link href={l.href} className={`display block py-1 text-[44px] ${active(l.href) ? 'text-white' : 'text-white/35'}`}>{l.label}</Link>
                </motion.li>
              ))}
            </motion.ul>
          </motion.div>
        )}
      </AnimatePresence>
    </>
  );
}

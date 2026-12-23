import React, { useLayoutEffect, useRef, useEffect } from 'react';
import {
  Plus, Play, Pause, Globe, FolderOpen, Settings, Info, Search, X, Clock, Layers, Download, Upload, ListX
} from 'lucide-react';
import { useT } from '../i18n';
import { openExternal } from '../native';

// Üst çubuğun en dar hali (index.css'teki son data-fit kademesi)
const MAX_FIT_LEVEL = 5;

export default function Navbar({
  sidebarWidth,
  onOpenAddModal,
  onOpenBatchModal,
  onStartAll,
  onPauseAll,
  onOpenSchedulerModal,
  schedulerEnabled = false,
  onOpenSnifferModal,
  onExportDownloads,
  onImportDownloads,
  onOpenClearModal,
  onOpenSettingsModal,
  onOpenAboutModal,
  onOpenDownloadRootDir,
  searchQuery = '',
  onSearchChange,
  isSearchOpen = false,
  onToggleSearch,
  searchInputRef
}) {
  const { t } = useT();
  const headerRef = useRef(null);
  const toolbarRef = useRef(null);
  const rowRef = useRef(null);
  const subRef = useRef(null);

  const handleBrandClick = () => {
    openExternal('https://deepnodestudios.net/DDM/');
  };

  // Tagline'ı üst satırla (DeepNode + ULTRA) birebir aynı noktada bitir:
  // gerçek metin genişliğini ölç, font boyutu + harf aralığıyla tam sığdır.
  useLayoutEffect(() => {
    const fitTagline = () => {
      const row = rowRef.current;
      const sub = subRef.current;
      if (!row || !sub) return;
      sub.style.fontSize = '';
      sub.style.letterSpacing = '';
      // Hedef genişlik: satır başından ULTRA rozetinin GERÇEK sağ kenarına kadar.
      // (.brand-row kutusu grid içinde esneyebildiği için row genişliği kullanılamaz)
      const rowLeft = row.getBoundingClientRect().left;
      const badge = row.querySelector('.brand-badge');
      const targetW = (badge ? badge.getBoundingClientRect().right : row.getBoundingClientRect().right) - rowLeft;
      const w0 = sub.getBoundingClientRect().width;
      if (!targetW || !w0) return;
      const base = parseFloat(getComputedStyle(sub).fontSize);
      const size = Math.min(base, base * (targetW / w0));
      sub.style.fontSize = size.toFixed(2) + 'px';
      const w1 = sub.getBoundingClientRect().width;
      const chars = (sub.textContent || '').length;
      // letter-spacing son karakterden SONRA da boşluk ekler; görünen son glifin
      // rozetle aynı noktada bitmesi için (chars - 1) aralığa bölünür.
      if (chars > 1) sub.style.letterSpacing = ((targetW - w1) / (chars - 1)).toFixed(3) + 'px';
    };
    // Düğmeler sığmıyorsa logonun üstüne binmesin: gerçek genişlik ölçülür ve
    // sığana kadar kademe kademe sıkıştırılır (index.css → .top-navbar[data-fit]).
    // Sabit pencere genişliği yetmez; yazı uzunluğu dile göre çok değişiyor.
    const fit = () => {
      const header = headerRef.current;
      const toolbar = toolbarRef.current;
      if (!header || !toolbar) return;
      for (let level = 0; level <= MAX_FIT_LEVEL; level++) {
        header.dataset.fit = String(level);
        if (level === 0) fitTagline();
        const edges = [...toolbar.children].map((el) => el.getBoundingClientRect());
        const needed = Math.max(...edges.map((r) => r.right)) - Math.min(...edges.map((r) => r.left));
        if (needed <= toolbar.clientWidth + 0.5) break;
      }
    };
    fit();
    // Web fontu geç yüklenirse ölçüm değişir — tekrar hesapla
    if (document.fonts && document.fonts.ready) {
      document.fonts.ready.then(fit).catch(() => {});
    }
    let lastWidth = headerRef.current ? headerRef.current.clientWidth : 0;
    const observer = new ResizeObserver(() => {
      const width = headerRef.current ? headerRef.current.clientWidth : 0;
      if (width === lastWidth) return; // yalnız yükseklik değişti
      lastWidth = width;
      fit();
    });
    if (headerRef.current) observer.observe(headerRef.current);
    return () => observer.disconnect();
  }, [t, isSearchOpen, Boolean(searchQuery)]);

  return (
    <header className="top-navbar" ref={headerRef}>
      <div className="brand-section">
        <div
          className="brand-clickable"
          onClick={handleBrandClick}
          title="https://deepnodestudios.net/DDM/"
        >
          <div className="brand-icon">
            <img src="/branding/deepnode-app-icon.png" alt="" />
          </div>
          <div className="brand-text">
            <div className="brand-row" ref={rowRef}>
              <span className="brand-title">DeepNode</span>
              <span className="brand-badge">ULTRA</span>
            </div>
            <div className="brand-sub" ref={subRef}>{t('nav_tagline')}</div>
          </div>
        </div>
      </div>

      <div className="action-toolbar" ref={toolbarRef}>
        <button className="btn-add" onClick={onOpenAddModal} title={`${t('nav_add')} (Insert)`}>
          <span className="btn-add-plus"><Plus size={15} /></span>
          <span className="btn-label">{t('nav_add')}</span>
        </button>

        <button className="btn-batch" onClick={onOpenBatchModal} title={t('nav_batch') || 'Toplu İndirme'}>
          <Layers size={15} />
          <span className="btn-label">{t('nav_batch') || 'Toplu İndirme'}</span>
        </button>

        <button className="btn-sniff" onClick={onOpenSnifferModal} title={`${t('nav_sniffer')} (Ctrl+L)`}>
          <Globe size={16} /> <span className="btn-label">{t('nav_sniffer')}</span>
        </button>

        <span className="toolbar-sep" />

        <div className="seg-actions">
          <button className="seg-action seg-start" onClick={onStartAll} title={t('nav_start_all')}>
            <Play size={15} /> <span className="btn-label">{t('nav_start_all')}</span>
          </button>
          <span className="seg-divider" />
          <button className="seg-action seg-pause" onClick={onPauseAll} title={t('nav_pause_all')}>
            <Pause size={15} /> <span className="btn-label">{t('nav_pause_all')}</span>
          </button>
          <span className="seg-divider" />
          <button
            className={`seg-action ${schedulerEnabled ? 'seg-active' : ''}`}
            onClick={onOpenSchedulerModal}
            title={t('net_scheduler')}
            style={{ position: 'relative' }}
          >
            <Clock size={15} />
            <span className="btn-label">{t('net_scheduler')}</span>
            {schedulerEnabled && (
              <span
                style={{
                  position: 'absolute',
                  top: '6px',
                  right: '6px',
                  width: '6px',
                  height: '6px',
                  borderRadius: '50%',
                  background: '#22c55e',
                  boxShadow: '0 0 6px #22c55e'
                }}
                title={t('chk_scheduler')}
              />
            )}
          </button>
        </div>

        <span className="toolbar-sep" />

        {/* Arama butonu / Genişleyen arama çubuğu (Seçenek A) */}
        <div className="nav-search-wrap">
          {isSearchOpen || searchQuery ? (
            <div className="nav-search-box">
              <Search size={15} className="nav-search-icon" />
              <input
                ref={searchInputRef}
                type="text"
                className="nav-search-input"
                value={searchQuery}
                onChange={(e) => onSearchChange(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Escape') {
                    if (searchQuery) onSearchChange('');
                    else onToggleSearch(false);
                  }
                }}
                placeholder={t('search_placeholder')}
                autoFocus
              />
              {searchQuery ? (
                <button
                  type="button"
                  className="nav-search-btn"
                  onClick={() => {
                    onSearchChange('');
                    searchInputRef?.current?.focus();
                  }}
                  title={t('btn_clear_search')}
                >
                  <X size={14} />
                </button>
              ) : (
                <button
                  type="button"
                  className="nav-search-btn"
                  onClick={() => onToggleSearch(false)}
                  title="Kapat (Esc)"
                >
                  <X size={14} />
                </button>
              )}
            </div>
          ) : (
            <button
              className={`tb-btn ${searchQuery ? 'tb-btn-active' : ''}`}
              onClick={() => onToggleSearch(true)}
              title={`${t('nav_search')} (Ctrl+F)`}
            >
              <Search size={18} />
            </button>
          )}
        </div>

        <button className="tb-btn" onClick={onImportDownloads} title={t('nav_import') || 'İndirme Listesini İçe Aktar (.txt / .json)'}>
          <Upload size={18} />
        </button>

        <button className="tb-btn" onClick={onExportDownloads} title={t('nav_export') || 'İndirme Listesini Dışa Aktar (.txt)'}>
          <Download size={18} />
        </button>

        <button className="tb-btn" onClick={onOpenClearModal} title={t('clear_title')}>
          <ListX size={18} />
        </button>

        <button className="tb-btn" onClick={onOpenDownloadRootDir} title={t('nav_open_download_folder')}>
          <FolderOpen size={18} />
        </button>

        <button className="tb-btn" onClick={onOpenSettingsModal} title={t('nav_settings')}>
          <Settings size={18} />
        </button>

        <button className="tb-btn" onClick={onOpenAboutModal} title={t('nav_about')}>
          <Info size={18} />
        </button>
      </div>
    </header>
  );
}

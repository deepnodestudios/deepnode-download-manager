import React, { useState, useEffect, useRef, useCallback, useMemo } from 'react';
import { createPortal } from 'react-dom';
import {
  Play, Pause, Trash2, Layers, Video, Music, Archive, FileText, Cpu, Image as ImageIcon, Folder, FolderOpen, ExternalLink, AlertCircle, CheckCircle2, Clock,
  RotateCcw, Link2, Edit3, Info, XCircle, CheckSquare, Square, DownloadCloud, RefreshCw, ChevronUp, ChevronDown, ArrowUpDown, Search, ArrowUp, ArrowDown, ChevronsUp, ChevronsDown, Gauge
} from 'lucide-react';
import { useT, queueLabel, errorText } from '../i18n';
import { isElectron, popupDownloadMenu } from '../native';
import RefreshUrlModal from './RefreshUrlModal';

// Sabit sütun genişlikleri (px) — içerik değişse bile sütunlar yatay kaymaz.
// Kullanıcı ayraçları sürükleyerek değiştirebilir; tercihler localStorage'da saklanır.
const DEFAULT_COL_ORDER = ['select', 'name', 'size', 'progress', 'speed', 'eta', 'status', 'date', 'actions'];
// Dosya adı esnektir ve kalan TÜM alanı alır; diğerleri içeriğin sığdığı kadar dar.
const DEFAULT_COL_WIDTHS = { select: 36, size: 90, progress: 80, speed: 92, eta: 80, status: 136, date: 88, actions: 164 };
const MIN_COL_WIDTH = 56;
const MIN_NAME_WIDTH = 200;

// Hataya düştü ama bir süre sonra kendiliğinden yeniden denenecek
const isWaitingRetry = (item) => item.status === 'error' && Boolean(item.retryAt);
const canPauseItem = (item) => item.status === 'downloading' || isWaitingRetry(item);

// Eklenme zamanı kimlikte saklıdır: "dl_<zaman>_<rastgele>"
function addedAt(item) {
  const d = new Date(parseInt(item.id.split('_')[1], 10));
  return {
    date: d.toLocaleDateString(undefined, { year: 'numeric', month: '2-digit', day: '2-digit' }),
    time: d.toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' })
  };
}
const COL_WIDTHS_KEY = 'dn-col-widths-v2';
const COL_ORDER_KEY = 'dn-col-order';

export default function DownloadList({
  downloads,
  searchQuery = '',
  onClearSearch,
  onStart,
  onPause,
  onDelete,
  onBulkDelete,
  onInspectChunks,
  onOpenFile,
  onRevealFolder,
  onRedownload,
  onRename,
  onCopyUrl,
  onShowProperties,
  onSetPriority,
  queues = [],
  onMoveToQueue,
  shortcutsEnabled = true
}) {
  const { t } = useT();
  const [menu, setMenu] = useState(null); // { x, y, item }
  const [selectedIds, setSelectedIds] = useState(new Set());
  const [focusedIndex, setFocusedIndex] = useState(-1);
  // Odak satırını kimlikle takip et: hız/tarih/sıralama değişince indeks kaysa da
  // Delete/Enter aynı indirmeye etki etsin (yanlış dosya silinmesin).
  const focusedIdRef = useRef(null);
  const [dragBox, setDragBox] = useState(null); // { x1, y1, x2, y2 } in container coords
  const [refreshingItem, setRefreshingItem] = useState(null);
  const [speedLimitTarget, setSpeedLimitTarget] = useState(null);
  const [sortConfig, setSortConfig] = useState({ key: null, direction: 'desc' });

  const sortedDownloads = useMemo(() => {
    if (!sortConfig.key) return downloads;
    return [...downloads].sort((a, b) => {
      let aVal = a[sortConfig.key];
      let bVal = b[sortConfig.key];
      
      if (sortConfig.key === 'name') {
        aVal = (a.filename || '').toLowerCase();
        bVal = (b.filename || '').toLowerCase();
      } else if (sortConfig.key === 'size') {
        aVal = a.totalSize || 0;
        bVal = b.totalSize || 0;
      } else if (sortConfig.key === 'progress') {
        const getPct = (x) => typeof x.percent === 'number' && !isNaN(x.percent) ? x.percent : (x.totalSize > 0 ? (x.downloadedBytes / x.totalSize) * 100 : 0);
        aVal = getPct(a);
        bVal = getPct(b);
      } else if (sortConfig.key === 'date') {
        aVal = parseInt(a.id.split('_')[1]) || 0;
        bVal = parseInt(b.id.split('_')[1]) || 0;
      } else if (sortConfig.key === 'speed' || sortConfig.key === 'eta' || sortConfig.key === 'status') {
        aVal = a[sortConfig.key] || 0;
        bVal = b[sortConfig.key] || 0;
      }

      if (aVal < bVal) return sortConfig.direction === 'asc' ? -1 : 1;
      if (aVal > bVal) return sortConfig.direction === 'asc' ? 1 : -1;
      return 0;
    });
  }, [downloads, sortConfig]);

  const handleSort = (key) => {
    if (key === 'select' || key === 'actions') return;
    setSortConfig(prev => {
      if (prev.key === key) {
        return { key, direction: prev.direction === 'asc' ? 'desc' : 'asc' };
      }
      return { key, direction: 'desc' };
    });
  };

  const handleRefreshUrlSubmit = async (id, newUrl) => {
    try {
      const res = await fetch(`/api/download/${id}/update-url`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ url: newUrl })
      });
      if (!res.ok) {
        const data = await res.json().catch(() => ({}));
        throw new Error(data.error || `HTTP ${res.status}`);
      }
      if (onStart) {
        onStart(id);
      }
    } catch (err) {
      console.error('Failed to update download URL:', err);
      alert(err.message);
      throw err;
    }
  };

  const handleMoveDownload = async (id, direction) => {
    try {
      await fetch(`/api/download/${id}/move`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ direction })
      });
    } catch (err) {
      console.error('Failed to move download:', err);
    }
  };
  const lastClickedIndex = useRef(-1);
  const containerRef = useRef(null);
  const dragState = useRef(null); // { startX, startY, ctrlHeld }

  // --- Sütun genişlikleri (sürüklenerek ayarlanabilir) ---
  const [colWidths, setColWidths] = useState(() => {
    try {
      const saved = JSON.parse(localStorage.getItem(COL_WIDTHS_KEY));
      if (saved && typeof saved === 'object') return { ...DEFAULT_COL_WIDTHS, ...saved };
    } catch (e) { }
    return DEFAULT_COL_WIDTHS;
  });
  
  const [colOrder, setColOrder] = useState(() => {
    try {
      const saved = JSON.parse(localStorage.getItem(COL_ORDER_KEY));
      if (Array.isArray(saved) && saved.length === DEFAULT_COL_ORDER.length) return saved;
    } catch (e) { }
    return DEFAULT_COL_ORDER;
  });
  const resizeState = useRef(null);

  const handleDragStart = (e, colId) => {
    if (colId === 'select' || colId === 'actions') return;
    e.dataTransfer.setData('text/plain', colId);
  };
  const handleDrop = (e, targetColId) => {
    e.preventDefault();
    const sourceColId = e.dataTransfer.getData('text/plain');
    if (!sourceColId || sourceColId === targetColId) return;
    if (sourceColId === 'select' || targetColId === 'select' || sourceColId === 'actions' || targetColId === 'actions') return;

    setColOrder(prev => {
      const next = [...prev];
      const fromIdx = next.indexOf(sourceColId);
      const toIdx = next.indexOf(targetColId);
      if (fromIdx > -1 && toIdx > -1) {
        next.splice(fromIdx, 1);
        next.splice(toIdx, 0, sourceColId);
        try { localStorage.setItem(COL_ORDER_KEY, JSON.stringify(next)); } catch (err) {}
      }
      return next;
    });
  };
  const handleDragOver = (e) => { e.preventDefault(); }; // { key, startX, startW }

  const startColResize = useCallback((e, key) => {
    e.preventDefault();
    e.stopPropagation();
    resizeState.current = { key, startX: e.clientX, startW: colWidths[key] || e.target.closest('th').offsetWidth };
    const onMove = (ev) => {
      if (!resizeState.current) return;
      const { key: k, startX, startW } = resizeState.current;
      const w = Math.max(MIN_COL_WIDTH, Math.round(startW + (ev.clientX - startX)));
      setColWidths(prev => (prev[k] === w ? prev : { ...prev, [k]: w }));
    };
    const onUp = () => {
      resizeState.current = null;
      window.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
      document.body.style.cursor = '';
      setColWidths(prev => {
        try { localStorage.setItem(COL_WIDTHS_KEY, JSON.stringify(prev)); } catch (err) { /* kota dolu vb. */ }
        return prev;
      });
    };
    window.addEventListener('mousemove', onMove);
    window.addEventListener('mouseup', onUp);
    document.body.style.cursor = 'col-resize';
  }, [colWidths]);

  const totalColWidth = Object.values(colWidths).reduce((a, b) => a + (typeof b === 'number' ? b : 0), 0) + (typeof colWidths.name === 'number' ? 0 : MIN_NAME_WIDTH);

  // --- Selection helpers ---
  const toggleSelect = useCallback((id) => {
    setSelectedIds(prev => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id); else next.add(id);
      return next;
    });
  }, []);

  const selectRange = useCallback((fromIdx, toIdx) => {
    const start = Math.min(fromIdx, toIdx);
    const end = Math.max(fromIdx, toIdx);
    setSelectedIds(() => {
      const next = new Set();
      for (let i = start; i <= end; i++) {
        if (sortedDownloads[i]) next.add(sortedDownloads[i].id);
      }
      return next;
    });
  }, [sortedDownloads]);

  const selectAll = useCallback(() => {
    setSelectedIds(new Set(sortedDownloads.map(d => d.id)));
  }, [sortedDownloads]);

  const clearSelection = useCallback(() => {
    setSelectedIds(new Set());
    setFocusedIndex(-1);
    lastClickedIndex.current = -1;
  }, []);

  // --- Row click handler (Ctrl/Shift/Normal) ---
  const handleRowClick = useCallback((e, index, item) => {
    if (e.ctrlKey || e.metaKey) {
      toggleSelect(item.id);
      lastClickedIndex.current = index;
      setFocusedIndex(index);
    } else if (e.shiftKey && lastClickedIndex.current >= 0) {
      selectRange(lastClickedIndex.current, index);
      setFocusedIndex(index);
    } else {
      setSelectedIds(new Set([item.id]));
      lastClickedIndex.current = index;
      setFocusedIndex(index);
    }
  }, [toggleSelect, selectRange]);

  const bulkDelete = useCallback(() => {
    const ids = [...selectedIds].filter(Boolean);
    if (ids.length === 0) return;
    if (ids.length > 1) {
      onBulkDelete && onBulkDelete(ids);
    } else {
      onDelete && onDelete(ids[0]);
    }
    clearSelection();
  }, [selectedIds, onDelete, onBulkDelete, clearSelection]);

  const bulkPause = useCallback(() => {
    selectedIds.forEach(id => {
      const item = downloads.find(d => d.id === id);
      if (item && canPauseItem(item)) onPause(id);
    });
  }, [selectedIds, downloads, onPause]);

  const bulkResume = useCallback(() => {
    selectedIds.forEach(id => {
      const item = downloads.find(d => d.id === id);
      if (item && (item.status === 'paused' || item.status === 'queued' || item.status === 'error')) onStart(id);
    });
  }, [selectedIds, downloads, onStart]);

  // --- Keyboard shortcuts ---
  useEffect(() => {
    const handleKeyDown = (e) => {
      // Açık bir modal/onay penceresi varken (ör. silme onayı) Delete/Enter
      // arka plandaki listeyi etkilememeli. Liste içindeki yenileme / hız
      // sınırı pencereleri de aynı şekilde kısayolları kilitlemeli.
      if (!shortcutsEnabled || refreshingItem || speedLimitTarget) return;
      // Skip if typing in an input/textarea — but checkbox/radio/button focus
      // (row selection) must NOT swallow shortcuts like Delete
      const tag = e.target.tagName.toLowerCase();
      const type = (e.target.type || '').toLowerCase();
      const editable = tag === 'textarea' || tag === 'select' || e.target.isContentEditable ||
        (tag === 'input' && !['checkbox', 'radio', 'button', 'range'].includes(type));
      if (editable) return;
      if (sortedDownloads.length === 0) return;

      switch (e.key) {
        case 'ArrowDown': {
          e.preventDefault();
          const next = Math.min(focusedIndex + 1, sortedDownloads.length - 1);
          setFocusedIndex(next);
          if (e.shiftKey) {
            selectRange(lastClickedIndex.current >= 0 ? lastClickedIndex.current : next, next);
          } else if (!e.ctrlKey) {
            setSelectedIds(new Set([sortedDownloads[next].id]));
            lastClickedIndex.current = next;
          }
          break;
        }
        case 'ArrowUp': {
          e.preventDefault();
          const prev = Math.max(focusedIndex - 1, 0);
          setFocusedIndex(prev);
          if (e.shiftKey) {
            selectRange(lastClickedIndex.current >= 0 ? lastClickedIndex.current : prev, prev);
          } else if (!e.ctrlKey) {
            setSelectedIds(new Set([sortedDownloads[prev].id]));
            lastClickedIndex.current = prev;
          }
          break;
        }
        case ' ':
        case 'Spacebar': {
          e.preventDefault();
          if (focusedIndex >= 0 && focusedIndex < sortedDownloads.length) {
            toggleSelect(sortedDownloads[focusedIndex].id);
          }
          break;
        }
        case 'a':
        case 'A': {
          if (e.ctrlKey || e.metaKey) {
            e.preventDefault();
            selectAll();
          }
          break;
        }
        case 'Delete': {
          if (selectedIds.size > 0) {
            e.preventDefault();
            bulkDelete();
          }
          break;
        }
        case 'Enter': {
          if (selectedIds.size === 1 && focusedIndex >= 0) {
            e.preventDefault();
            // Focus indeksi liste değişince kayabilir; daima SEÇİLİ öğeyi aç.
            const selectedId = [...selectedIds][0];
            const item = sortedDownloads.find(d => d.id === selectedId);
            if (item && item.status === 'completed') onOpenFile && onOpenFile(item.id);
            else if (item) onShowProperties && onShowProperties(item);
          }
          break;
        }
        case 'Escape': {
          clearSelection();
          break;
        }
        default:
          break;
      }
    };

    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [sortedDownloads, focusedIndex, selectedIds, toggleSelect, selectAll, selectRange, bulkDelete, clearSelection, onOpenFile, onShowProperties, shortcutsEnabled, refreshingItem, speedLimitTarget]);

  // Liste değiştiğinde (silme/filtre/sıralama) seçim ve focus'u geçerli öğelerle sınırla:
  // aksi halde Delete/Enter artık görünmeyen bir öğeye etki edebiliyordu.
  useEffect(() => {
    const validIds = new Set(sortedDownloads.map(d => d.id));
    setSelectedIds(prev => {
      let changed = false;
      const next = new Set();
      for (const id of prev) {
        if (validIds.has(id)) next.add(id);
        else changed = true;
      }
      return changed ? next : prev;
    });
    setFocusedIndex(prev => {
      if (sortedDownloads.length === 0) return -1;
      const focusedId = focusedIdRef.current;
      const byId = focusedId ? sortedDownloads.findIndex(d => d.id === focusedId) : -1;
      if (byId !== -1) return byId;
      return Math.min(prev, sortedDownloads.length - 1);
    });
  }, [sortedDownloads]);

  // Geçerli odak indeksinin kimliğini ref'te tut (listeden bağımsız).
  useEffect(() => {
    focusedIdRef.current = sortedDownloads[focusedIndex]?.id ?? null;
  }, [focusedIndex, sortedDownloads]);

  // Scroll focused row into view
  useEffect(() => {
    if (focusedIndex < 0 || !containerRef.current) return;
    const rows = containerRef.current.querySelectorAll('tbody tr');
    if (rows[focusedIndex]) {
      rows[focusedIndex].scrollIntoView({ block: 'nearest', behavior: 'smooth' });
    }
  }, [focusedIndex]);

  // --- Drag (rubber-band) selection ---
  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;

    const getRelPos = (e) => {
      const rect = container.getBoundingClientRect();
      return { x: e.clientX - rect.left + container.scrollLeft, y: e.clientY - rect.top + container.scrollTop };
    };

    const hitTestRows = (box) => {
      const rows = container.querySelectorAll('tbody tr');
      const ids = new Set();
      const bx1 = Math.min(box.x1, box.x2);
      const bx2 = Math.max(box.x1, box.x2);
      const by1 = Math.min(box.y1, box.y2);
      const by2 = Math.max(box.y1, box.y2);
      rows.forEach((row, i) => {
        const rr = row.getBoundingClientRect();
        const cr = container.getBoundingClientRect();
        const ry1 = rr.top - cr.top + container.scrollTop;
        const ry2 = ry1 + rr.height;
        // Check vertical overlap
        if (ry2 >= by1 && ry1 <= by2) {
          if (sortedDownloads[i]) ids.add(sortedDownloads[i].id);
        }
      });
      return ids;
    };

    const onMouseDown = (e) => {
      // Only start drag on left button, not on a row/interactive element
      if (e.button !== 0) return;
      const target = e.target;
      if (target.closest('tr') || target.closest('button') || target.closest('a') || target.closest('.row-checkbox')) return;
      const pos = getRelPos(e);
      dragState.current = { startX: pos.x, startY: pos.y, ctrlHeld: e.ctrlKey || e.metaKey };
      setDragBox({ x1: pos.x, y1: pos.y, x2: pos.x, y2: pos.y });
      if (!dragState.current.ctrlHeld) {
        setSelectedIds(new Set());
      }
    };

    const onMouseMove = (e) => {
      if (!dragState.current) return;
      e.preventDefault();
      const pos = getRelPos(e);
      const box = { x1: dragState.current.startX, y1: dragState.current.startY, x2: pos.x, y2: pos.y };
      setDragBox(box);
      const hitIds = hitTestRows(box);
      if (dragState.current.ctrlHeld) {
        setSelectedIds(prev => {
          const next = new Set(prev);
          hitIds.forEach(id => next.add(id));
          return next;
        });
      } else {
        setSelectedIds(hitIds);
      }
    };

    const onMouseUp = () => {
      if (!dragState.current) return;
      dragState.current = null;
      setDragBox(null);
    };

    container.addEventListener('mousedown', onMouseDown);
    window.addEventListener('mousemove', onMouseMove);
    window.addEventListener('mouseup', onMouseUp);
    return () => {
      container.removeEventListener('mousedown', onMouseDown);
      window.removeEventListener('mousemove', onMouseMove);
      window.removeEventListener('mouseup', onMouseUp);
    };
  }, [sortedDownloads]);

  useEffect(() => {
    if (!menu) return;
    const close = () => setMenu(null);
    window.addEventListener('click', close);
    window.addEventListener('resize', close);
    window.addEventListener('scroll', close, true);
    const onEsc = (e) => { if (e.key === 'Escape') close(); };
    window.addEventListener('keydown', onEsc);
    return () => {
      window.removeEventListener('click', close);
      window.removeEventListener('resize', close);
      window.removeEventListener('scroll', close, true);
      window.removeEventListener('keydown', onEsc);
    };
  }, [menu]);

  const openMenu = (e, item) => {
    e.preventDefault();
    e.stopPropagation();
    // Menü daima tıklanan noktada açılır; viewport'a sığdırmak için kaydırılmaz
    // (gerekirse pencereden uzun olabilir — kullanıcı tercihi).
    setMenu({ x: e.clientX, y: e.clientY, item });
  };

  const run = (fn, ...args) => { setMenu(null); if (fn) fn(...args); };

  // --- Native (pencereden bağımsız) sağ tık menüsü ---
  // Electron'da DOM menüsü pencere sınırlarında kırpılıyor. Menü öğeleri main
  // sürecine gönderilir ve yerel OS menüsü olarak imleç konumunda açılır.
  const buildMenuItems = (item) => {
    const it = [];
    if (item.status === 'completed') it.push({ command: 'open', label: t('ctx_open') });
    it.push({ command: 'reveal', label: t('ctx_open_folder') });
    it.push({ type: 'separator' });
    if (canPauseItem(item)) it.push({ command: 'pause', label: t('ctx_pause') });
    if (item.status !== 'downloading' && item.status !== 'completed') it.push({ command: 'start', label: t('ctx_start') });
    it.push({ command: 'redownload', label: t('ctx_redownload') });
    it.push({ command: 'refreshurl', label: t('ctx_refresh_url') });
    it.push({ command: 'rename', label: t('ctx_rename') });
    it.push({ command: 'speedlimit', label: t('ctx_speed_limit') || 'Özel Hız Sınırı Belirle...' });
    it.push({ type: 'separator' });
    if (queues && queues.length > 1) {
      it.push({
        label: t('ctx_move_to_queue') || 'Kuyruğa Taşı',
        submenu: queues.map(q => ({
          command: `queue:${q.id}`,
          label: (item.queueId || 'main') === q.id ? `✓ ${queueLabel(t, q)}` : queueLabel(t, q)
        }))
      });
      it.push({ type: 'separator' });
    }
    it.push({ label: t('ctx_queue_order') || 'Kuyruk Sırası', submenu: [
      { command: 'move:up', label: t('ctx_move_up') || 'Yukarı Taşı' },
      { command: 'move:down', label: t('ctx_move_down') || 'Aşağı Taşı' },
      { command: 'move:top', label: t('ctx_move_top') || 'En Başa Al' },
      { command: 'move:bottom', label: t('ctx_move_bottom') || 'En Sona Al' }
    ] });
    it.push({ type: 'separator' });
    const pr = item.priority || 'normal';
    it.push({ label: t('ctx_priority'), submenu: [
      { command: 'priority:high', label: t('pri_high'), type: 'radio', checked: pr === 'high' },
      { command: 'priority:normal', label: t('pri_normal'), type: 'radio', checked: pr === 'normal' },
      { command: 'priority:low', label: t('pri_low'), type: 'radio', checked: pr === 'low' }
    ] });
    it.push({ type: 'separator' });
    it.push({ command: 'copyurl', label: t('ctx_copy_url') });
    it.push({ command: 'chunks', label: t('ctx_chunks') });
    it.push({ command: 'properties', label: t('ctx_properties') });
    it.push({ type: 'separator' });
    it.push({ command: 'remove', label: t('ctx_remove') });
    it.push({ command: 'deletefile', label: t('ctx_delete_file') });
    return it;
  };

  const runCommand = (cmd, item) => {
    if (!item) return;
    switch (cmd) {
      case 'open': onOpenFile && onOpenFile(item.id); break;
      case 'reveal': onRevealFolder && onRevealFolder(item.id); break;
      case 'start': onStart && onStart(item.id); break;
      case 'pause': onPause && onPause(item.id); break;
      case 'redownload': onRedownload && onRedownload(item); break;
      case 'refreshurl': setRefreshingItem(item); break;
      case 'rename': onRename && onRename(item); break;
      case 'speedlimit': setSpeedLimitTarget(item); break;
      case 'move:up': handleMoveDownload(item.id, 'up'); break;
      case 'move:down': handleMoveDownload(item.id, 'down'); break;
      case 'move:top': handleMoveDownload(item.id, 'top'); break;
      case 'move:bottom': handleMoveDownload(item.id, 'bottom'); break;
      case 'copyurl': onCopyUrl && onCopyUrl(item); break;
      case 'chunks': onInspectChunks && onInspectChunks(item); break;
      case 'properties': onShowProperties && onShowProperties(item); break;
      case 'remove': onDelete && onDelete(item.id, false); break;
      case 'deletefile': onDelete && onDelete(item.id, true); break;
      case 'priority:high': onSetPriority && onSetPriority(item.id, 'high'); break;
      case 'priority:normal': onSetPriority && onSetPriority(item.id, 'normal'); break;
      case 'priority:low': onSetPriority && onSetPriority(item.id, 'low'); break;
      default:
        if (cmd && cmd.startsWith('queue:')) {
          const targetQ = cmd.replace('queue:', '');
          onMoveToQueue && onMoveToQueue(item.id, targetQ);
        }
        break;
    }
  };

  const showMenu = (e, item) => {
    if (!item) return;
    const native = isElectron();
    if (!native) { openMenu(e, item); return; } // tarayıcı/dev: DOM menüsü
    e.preventDefault();
    e.stopPropagation();
    const x = e.clientX, y = e.clientY;
    Promise.resolve(popupDownloadMenu(buildMenuItems(item)))
      .then((cmd) => { if (cmd) runCommand(cmd, item); })
      .catch(() => setMenu({ x, y, item }));
  };
  const formatBytes = (bytes) => {
    if (!bytes || bytes === 0) return '0 B';
    const k = 1024;
    const sizes = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'];
    const i = Math.min(Math.floor(Math.log(bytes) / Math.log(k)), sizes.length - 1);
    return parseFloat((bytes / Math.pow(k, i)).toFixed(2)) + ' ' + sizes[i];
  };

  const formatSeconds = (sec) => {
    if (!sec || sec === Infinity || isNaN(sec)) return '--:--';
    const m = Math.floor(sec / 60);
    const s = sec % 60;
    return t('fmt_eta', { m, s: (s < 10 ? '0' : '') + s });
  };

  const getCategoryIcon = (cat) => {
    switch (cat) {
      case 'Video': return Video;
      case 'Music': return Music;
      case 'Compressed': return Archive;
      case 'Documents': return FileText;
      case 'Programs': return Cpu;
      case 'Images': return ImageIcon;
      default: return Folder;
    }
  };

  const categoryLabel = (cat) => {
    const key = 'catName_' + (cat || 'General');
    const v = t(key);
    return v !== key ? v : (cat || 'General');
  };

  const getStatusBadge = (status) => {
    switch (status) {
      case 'downloading':
        return <span className="status-pill status-downloading"><Play size={12} /> {t('st_downloading')}</span>;
      case 'merging':
        return <span className="status-pill status-merging"><Layers size={12} /> {t('st_merging')}</span>;
      case 'completed':
        return <span className="status-pill status-completed"><CheckCircle2 size={12} /> {t('st_completed')}</span>;
      case 'paused':
        return <span className="status-pill status-paused"><Pause size={12} /> {t('st_paused')}</span>;
      case 'queued':
        return <span className="status-pill status-queued"><Clock size={12} /> {t('st_queued')}</span>;
      case 'error':
        return <span className="status-pill status-error"><AlertCircle size={12} /> {t('st_error')}</span>;
      case 'canceled':
        return <span className="status-pill status-error" style={{background: 'var(--bg-hover)', color: 'var(--text-muted)', border: '1px solid var(--border-color)'}}><XCircle size={12} /> {t('st_canceled')}</span>;
      default:
        return <span className="status-pill status-queued">{status}</span>;
    }
  };

  const autoFitColumn = useCallback((colId) => {
    if (colId === 'select') return;
    let requiredWidth = MIN_COL_WIDTH;
    const canvas = document.createElement('canvas');
    const ctx = canvas.getContext('2d');

    if (ctx) {
      // 1. Başlık genişliğini ölç
      ctx.font = '700 11px Inter, system-ui, -apple-system, sans-serif';
      const headerTitle = t('th_' + (colId === 'name' ? 'filename' : colId));
      const headerW = ctx.measureText(headerTitle || '').width + 50;
      requiredWidth = Math.max(requiredWidth, headerW);

      // 2. Listedeki satırların içerik genişliğini ölç
      if (colId === 'name') {
        ctx.font = '600 13px Inter, system-ui, -apple-system, sans-serif';
        let maxTextW = 0;
        for (const item of downloads) {
          const name = item.filename || '';
          const w = ctx.measureText(name).width;
          if (w > maxTextW) maxTextW = w;
        }
        // İkon (28px) + Boşluk (9px) + Hücre dolgusu (24px) + Kenar payı (24px)
        const contentW = maxTextW + 28 + 9 + 24 + 24;
        requiredWidth = Math.max(requiredWidth, contentW);
      } else if (colId === 'size') {
        ctx.font = '600 13px "JetBrains Mono", ui-monospace, monospace, sans-serif';
        let maxRowW = 0;
        for (const item of downloads) {
          const s1 = formatBytes(item.downloadedBytes);
          const s2 = formatBytes(item.totalSize);
          const w = Math.max(ctx.measureText(s1).width, ctx.measureText(s2).width);
          if (w > maxRowW) maxRowW = w;
        }
        requiredWidth = Math.max(requiredWidth, maxRowW + 36);
      } else if (colId === 'progress') {
        ctx.font = '600 13px "JetBrains Mono", ui-monospace, monospace, sans-serif';
        let maxRowW = 0;
        for (const item of downloads) {
          const percent = item.status === 'completed'
            ? 100
            : (typeof item.percent === 'number' && !isNaN(item.percent)
                ? Math.min(100, Math.max(0, Math.round(item.percent)))
                : (item.totalSize > 0 ? Math.min(100, Math.round((item.downloadedBytes / item.totalSize) * 100)) : 0));
          const str = (item.preflight && item.status === 'downloading' ? `${t('st_scanning')} ` : '') + t('pct', { n: percent });
          const w = ctx.measureText(str).width;
          if (w > maxRowW) maxRowW = w;
        }
        requiredWidth = Math.max(requiredWidth, maxRowW + 36);
      } else if (colId === 'speed') {
        ctx.font = '600 13px "JetBrains Mono", ui-monospace, monospace, sans-serif';
        let maxRowW = 0;
        for (const item of downloads) {
          const s = item.status === 'downloading' ? `${formatBytes(item.speed)}/s` : '-';
          const w = ctx.measureText(s).width;
          if (w > maxRowW) maxRowW = w;
        }
        requiredWidth = Math.max(requiredWidth, maxRowW + 36);
      } else if (colId === 'eta') {
        ctx.font = '600 13px "JetBrains Mono", ui-monospace, monospace, sans-serif';
        let maxRowW = 0;
        for (const item of downloads) {
          const s = item.status === 'downloading' ? formatSeconds(item.eta) : '-';
          const w = ctx.measureText(s).width;
          if (w > maxRowW) maxRowW = w;
        }
        requiredWidth = Math.max(requiredWidth, maxRowW + 36);
      } else if (colId === 'status') {
        ctx.font = '600 12px Inter, system-ui, sans-serif';
        let maxRowW = 0;
        for (const item of downloads) {
          let label = item.status;
          if (item.status === 'downloading') label = t('st_downloading');
          else if (item.status === 'merging') label = t('st_merging');
          else if (item.status === 'completed') label = t('st_completed');
          else if (item.status === 'paused') label = t('st_paused');
          else if (item.status === 'queued') label = t('st_queued');
          else if (item.status === 'error') label = t('st_error');
          else if (item.status === 'canceled') label = t('st_canceled');
          const w = ctx.measureText(label || '').width + 32;
          if (w > maxRowW) maxRowW = w;
        }
        requiredWidth = Math.max(requiredWidth, maxRowW + 36);
      } else if (colId === 'date') {
        ctx.font = '13px "JetBrains Mono", ui-monospace, monospace, sans-serif';
        let maxRowW = 0;
        for (const item of downloads) {
          const w = ctx.measureText(addedAt(item).date).width;
          if (w > maxRowW) maxRowW = w;
        }
        requiredWidth = Math.max(requiredWidth, maxRowW + 36);
      } else if (colId === 'actions') {
        requiredWidth = Math.max(requiredWidth, 180);
      }
    } else if (DEFAULT_COL_WIDTHS[colId]) {
      requiredWidth = DEFAULT_COL_WIDTHS[colId];
    }

    const finalW = Math.min(Math.max(MIN_COL_WIDTH, Math.ceil(requiredWidth)), 1400);

    setColWidths(prev => {
      const next = { ...prev, [colId]: finalW };
      try { localStorage.setItem(COL_WIDTHS_KEY, JSON.stringify(next)); } catch (err) { }
      return next;
    });
  }, [downloads, t]);

  if (downloads.length === 0) {
    if (searchQuery) {
      return (
        <div className="table-container empty-state">
          <div className="empty-icon"><Search size={44} /></div>
          <h3 className="empty-title">{t('search_no_results_title')}</h3>
          <p className="empty-desc">{t('search_no_results_desc', { query: searchQuery })}</p>
          {onClearSearch && (
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              onClick={onClearSearch}
              style={{ marginTop: '14px' }}
            >
              {t('btn_clear_search')}
            </button>
          )}
        </div>
      );
    }
    return (
      <div className="table-container empty-state">
        <div className="empty-icon"><DownloadCloud size={44} /></div>
        <h3 className="empty-title">{t('empty_title')}</h3>
        <p className="empty-desc">{t('empty_desc')}</p>
      </div>
    );
  }

  const canPause = [...selectedIds].some(id => {
    const item = downloads.find(d => d.id === id);
    return item && canPauseItem(item);
  });
  const canResume = [...selectedIds].some(id => {
    const item = downloads.find(d => d.id === id);
    return item && (item.status === 'paused' || item.status === 'queued' || item.status === 'error');
  });

  return (
    <>
      {/* Bulk Action Toolbar — çoklu seçimde header altından kayarak inen kalıcı çubuk */}
      {selectedIds.size > 0 && (
        <div className="bulk-toolbar">
          <span className="bulk-count">{t('bulk_selected', { n: selectedIds.size })}</span>
          <button className="btn btn-success" onClick={bulkResume} disabled={!canResume} title={t('tip_bulk_start')}>
            <Play size={14} /> {t('bulk_start')}
          </button>
          <button className="btn btn-warning" onClick={bulkPause} disabled={!canPause} title={t('tip_bulk_pause')}>
            <Pause size={14} /> {t('bulk_pause')}
          </button>
          <button className="btn btn-danger" onClick={bulkDelete} title={t('tip_bulk_delete')}>
            <Trash2 size={14} /> {t('bulk_delete')}
          </button>
          <button className="btn btn-secondary" onClick={clearSelection} title={t('tip_bulk_clear')}>
            <XCircle size={14} /> {t('bulk_clear')}
          </button>
        </div>
      )}

    <div className="table-container" ref={containerRef} tabIndex={0} style={{ outline: 'none', position: 'relative', userSelect: dragBox ? 'none' : undefined }}>
      {/* Rubber-band drag selection rectangle */}
      {dragBox && (
        <div
          className="drag-select-box"
          style={{
            position: 'absolute',
            left: Math.min(dragBox.x1, dragBox.x2),
            top: Math.min(dragBox.y1, dragBox.y2),
            width: Math.abs(dragBox.x2 - dragBox.x1),
            height: Math.abs(dragBox.y2 - dragBox.y1),
            pointerEvents: 'none',
            zIndex: 50,
          }}
        />
      )}

      <table
        className="dl-table"
        style={{ tableLayout: 'fixed', width: `max(100%, ${totalColWidth}px)` }}
      >
        <colgroup>
          {colOrder.map(colId => (
            <col key={colId} style={{ width: colWidths[colId] }} />
          ))}
          {/* Boş sütun yalnız kullanıcı ad sütununu elle sabitlediyse yer kaplar;
              eskiden boşluğun yarısını alıp dosya adını 3 harfe düşürüyordu. */}
          <col style={{ width: typeof colWidths.name === 'number' ? 'auto' : 0 }} />
        </colgroup>
        <thead>
          <tr>
            {colOrder.map(colId => {
              if (colId === 'select') return (
                <th key="select" style={{ textAlign: 'center' }}>
                  <button
                    className="select-all-btn"
                    title={t('tip_select_all')}
                    onClick={() => selectedIds.size === downloads.length ? clearSelection() : selectAll()}
                  >
                    {selectedIds.size === downloads.length ? <CheckSquare size={15} /> : <Square size={15} />}
                  </button>
                </th>
              );
              
              const isDrag = colId !== 'actions' && colId !== 'select';
              return (
                <th
                  key={colId}
                  style={{ textAlign: colId === 'name' ? 'left' : 'center', cursor: 'pointer' }}
                  onClick={() => handleSort(colId)}
                  draggable={isDrag}
                  onDragStart={isDrag ? (e) => handleDragStart(e, colId) : undefined}
                  onDragOver={isDrag ? handleDragOver : undefined}
                  onDrop={isDrag ? (e) => handleDrop(e, colId) : undefined}
                >
                  <div style={{ display: 'flex', alignItems: 'center', justifyContent: colId === 'name' ? 'flex-start' : 'center', gap: '4px' }}>
                    {t('th_' + (colId === 'name' ? 'filename' : colId))}
                    {sortConfig.key === colId ? (
                      sortConfig.direction === 'asc' ? <ChevronUp size={14} /> : <ChevronDown size={14} />
                    ) : (
                      isDrag && <ArrowUpDown size={12} style={{ opacity: 0.15 }} />
                    )}
                  </div>
                  {isDrag && (
                    <span
                      className="col-resizer"
                      onClick={(e) => e.stopPropagation()}
                      onDoubleClick={(e) => {
                        e.stopPropagation();
                        autoFitColumn(colId);
                      }}
                      onMouseDown={(e) => startColResize(e, colId)}
                    />
                  )}
                </th>
              );
            })}
            <th key="spacer"></th>
          </tr>
        </thead>
        <tbody>
          {sortedDownloads.map((item, index) => {
            const Icon = getCategoryIcon(item.category);
            const percent = item.status === 'completed'
              ? 100
              : (typeof item.percent === 'number' && !isNaN(item.percent)
                  ? Math.min(100, Math.max(0, Math.round(item.percent)))
                  : (item.totalSize > 0
                      ? Math.min(100, Math.round((item.downloadedBytes / item.totalSize) * 100))
                      : 0));
            const isSelected = selectedIds.has(item.id);
            const isFocused = focusedIndex === index;

            return (
              <tr
                key={item.id}
                className={`${isSelected ? 'row-selected' : ''} ${isFocused ? 'row-focused' : ''}`}
                onClick={(e) => handleRowClick(e, index, item)}
                onContextMenu={(e) => { if (!isSelected) { handleRowClick(e, index, item); } showMenu(e, item); }}
                onDoubleClick={() => { if (item.status === 'completed') onOpenFile && onOpenFile(item.id); }}
                style={{ cursor: 'pointer', userSelect: 'none' }}
                title={item.status === 'completed' ? t('tip_dblclick_open') : undefined}
                draggable={item.status === 'completed' && selectedIds.size <= 1}
                onDragStart={(e) => {
                  if (item.status === 'completed' && window.ddmNative && window.ddmNative.startDrag && item.savePath && selectedIds.size <= 1) {
                    e.preventDefault();
                    window.ddmNative.startDrag(item.savePath);
                  }
                }}
              >
                {colOrder.map(colId => {
                  switch(colId) {
                    case 'select': return (
                      <td key="select" style={{ textAlign: 'center', padding: 0 }}>
                        <span className="row-checkbox" onClick={(e) => { e.stopPropagation(); toggleSelect(item.id); setFocusedIndex(index); lastClickedIndex.current = index; }}>
                          {isSelected ? <CheckSquare size={15} color="var(--primary-2)" /> : <Square size={15} color="var(--text-dark)" />}
                        </span>
                      </td>
                    );
                    case 'name': return (
                      <td key="name">
                        <div className="filename-cell">
                          <div className={`file-icon-box cat-${item.category || 'General'}`}>
                            <Icon size={18} />
                          </div>
                          <div style={{ overflow: 'hidden', textOverflow: 'ellipsis' }}>
                            <div className="filename-main">{item.filename}</div>
                            {item.status === 'error' && item.errorMsg ? (
                              <div className="filename-sub" style={{ color: 'var(--danger)' }} title={[...new Set([errorText(t, item.errorMsg, item.errorKind), item.errorMsg])].join('\n')}>
                                {errorText(t, item.errorMsg, item.errorKind)}
                              </div>
                            ) : (
                              <div className="filename-sub">
                                {categoryLabel(item.category)} • {t('seg_parts', { n: item.segmentsCount || 8 })}
                              </div>
                            )}
                          </div>
                        </div>
                      </td>
                    );
                    case 'size': return (
                      <td key="size" style={{ fontFamily: 'var(--font-mono)', fontSize: '0.82rem', whiteSpace: 'nowrap', textAlign: 'center', padding: '5px 4px' }}>
                        <div className="cell-strong">{formatBytes(item.downloadedBytes)}</div>
                        <div style={{ color: 'var(--text-dark)', fontSize: '0.75rem' }}>{formatBytes(item.totalSize)}</div>
                      </td>
                    );
                    case 'progress': return (
                      <td key="progress" style={{ fontFamily: 'var(--font-mono)', fontSize: '0.82rem', whiteSpace: 'nowrap', textAlign: 'center' }}>
                        {item.preflight && item.status === 'downloading' ? `${t('st_scanning')} ` : ''}{t('pct', { n: percent })}
                      </td>
                    );
                    case 'speed': return (
                      <td key="speed" style={{ fontFamily: 'var(--font-mono)', fontSize: '0.82rem', color: 'var(--link)', fontWeight: '600', whiteSpace: 'nowrap', textAlign: 'center', padding: '5px 4px' }}>
                        {item.status === 'downloading' ? `${formatBytes(item.speed)}/s` : '-'}
                        {item.speedLimitKbps > 0 && (
                          <div style={{ fontSize: '10px', color: '#eab308', fontWeight: 600, display: 'flex', alignItems: 'center', justifyContent: 'center', gap: '3px', marginTop: '2px' }} title={t('tip_custom_speed_limit') || 'Özel Hız Limiti'}>
                            <Gauge size={10} /> {item.speedLimitKbps} KB/s
                          </div>
                        )}
                      </td>
                    );
                    case 'eta': return (
                      <td key="eta" style={{ fontFamily: 'var(--font-mono)', fontSize: '0.82rem', color: 'var(--text-muted)', whiteSpace: 'nowrap', textAlign: 'center', padding: '5px 4px' }}>
                        {item.status === 'downloading' ? formatSeconds(item.eta) : '-'}
                      </td>
                    );
                    case 'status': return (
                      <td key="status" style={{ textAlign: 'center', padding: '5px 4px' }}>
                        {isWaitingRetry(item) ? (
                          <>
                            <span className="status-pill status-paused"><Clock size={12} /> {t('st_waiting')}</span>
                            <div style={{ fontSize: '10px', color: 'var(--text-muted)', marginTop: '1px', whiteSpace: 'nowrap' }}>
                              {t('retry_at', { time: new Date(item.retryAt).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' }) })}
                            </div>
                          </>
                        ) : getStatusBadge(item.status)}
                        {item.virusAlert && (
                          <div style={{ fontSize: '10px', color: '#ef4444', fontWeight: 600, marginTop: '2px', display: 'flex', alignItems: 'center', justifyContent: 'center', gap: '3px' }} title={t('virus_alert')}>
                            <AlertCircle size={10} /> {t('virus_alert') || 'Virüs Uyarısı!'}
                          </div>
                        )}
                      </td>
                    );
                    case 'date': {
                      const added = addedAt(item);
                      return (
                        <td key="date" style={{ fontFamily: 'var(--font-mono)', fontSize: '0.78rem', color: 'var(--text-muted)', whiteSpace: 'nowrap', textAlign: 'center', padding: '5px 4px' }}>
                          <div>{added.date}</div>
                          <div style={{ color: 'var(--text-dark)', fontSize: '0.75rem' }}>{added.time}</div>
                        </td>
                      );
                    }
                    case 'actions': return (
                      <td
                        key="actions"
                        style={{ textAlign: 'center', padding: '5px 4px' }}
                        onClick={(e) => e.stopPropagation()}
                        onDoubleClick={(e) => e.stopPropagation()}
                      >
                        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'center', gap: '4px' }}>
                          {/* Kuyrukta Yukarı / Aşağı Taşı (üst üste: ad sütununa yer kalsın) */}
                          <div style={{ display: 'flex', flexDirection: 'column' }}>
                          <button
                            type="button"
                            className="btn btn-ghost btn-icon"
                            title={t('ctx_move_up') || 'Kuyrukta Yukarı Taşı'}
                            onClick={() => handleMoveDownload(item.id, 'up')}
                            style={{ padding: '2px', opacity: 0.5 }}
                          >
                            <ArrowUp size={12} />
                          </button>
                          <button
                            type="button"
                            className="btn btn-ghost btn-icon"
                            title={t('ctx_move_down') || 'Kuyrukta Aşağı Taşı'}
                            onClick={() => handleMoveDownload(item.id, 'down')}
                            style={{ padding: '2px', opacity: 0.5 }}
                          >
                            <ArrowDown size={12} />
                          </button>
                          </div>

                          {item.status === 'completed' && (
                            <button
                              className="btn btn-success btn-icon"
                              title={t('tip_open_file')}
                              onClick={() => onOpenFile && onOpenFile(item.id)}
                            >
                              <ExternalLink size={14} />
                            </button>
                          )}

                          <button
                            className="btn btn-secondary btn-icon"
                            title={t('tip_open_folder')}
                            onClick={() => onRevealFolder && onRevealFolder(item.id)}
                          >
                            <FolderOpen size={14} color="var(--link)" />
                          </button>

                          <button
                            className="btn btn-secondary btn-icon"
                            title={t('tip_chunks')}
                            onClick={() => onInspectChunks(item)}
                          >
                            <Layers size={14} color="var(--link)" />
                          </button>

                          {item.status === 'downloading' ? (
                            <button
                              className="btn btn-warning btn-icon"
                              title={t('tip_pause')}
                              onClick={() => onPause(item.id)}
                            >
                              <Pause size={14} />
                            </button>
                          ) : (item.status !== 'completed' && item.status !== 'canceled') ? (
                            <button
                              className="btn btn-success btn-icon"
                              title={t('tip_start')}
                              onClick={() => onStart(item.id)}
                            >
                              <Play size={14} />
                            </button>
                          ) : null}

                          <button
                            className="btn btn-danger btn-icon"
                            title={t('tip_delete')}
                            onClick={() => onDelete(item.id)}
                          >
                            <Trash2 size={14} />
                          </button>
                        </div>
                      </td>
                    );
                    default: return null;
                  }
                })}
                <td key="spacer"></td>
              </tr>
            );
          })}
        </tbody>
      </table>

      {menu && createPortal((
        <div
          className="dn-ctx"
          style={{ position: 'fixed', top: menu.y, left: menu.x, zIndex: 9999 }}
          onClick={(e) => e.stopPropagation()}
        >
          {menu.item.status === 'completed' && (
            <div className="dn-ctx-item" onClick={() => run(onOpenFile, menu.item.id)}>
              <ExternalLink size={14} /> {t('ctx_open')}
            </div>
          )}
          <div className="dn-ctx-item" onClick={() => run(onRevealFolder, menu.item.id)}>
            <FolderOpen size={14} /> {t('ctx_open_folder')}
          </div>

          <div className="dn-ctx-sep" />

          {canPauseItem(menu.item) && (
            <div className="dn-ctx-item" onClick={() => run(onPause, menu.item.id)}>
              <Pause size={14} /> {t('ctx_pause')}
            </div>
          )}
          {menu.item.status !== 'downloading' && menu.item.status !== 'completed' && (
            <div className="dn-ctx-item" onClick={() => run(onStart, menu.item.id)}>
              <Play size={14} /> {t('ctx_start')}
            </div>
          )}

          <div className="dn-ctx-item" onClick={() => run(onRedownload, menu.item)}>
            <RotateCcw size={14} /> {t('ctx_redownload')}
          </div>
          <div className="dn-ctx-item" onClick={() => run(() => setRefreshingItem(menu.item))}>
            <RefreshCw size={14} /> {t('ctx_refresh_url')}
          </div>
          <div className="dn-ctx-item" onClick={() => run(onRename, menu.item)}>
            <Edit3 size={14} /> {t('ctx_rename')}
          </div>
          <div className="dn-ctx-item" onClick={() => run(() => setSpeedLimitTarget(menu.item))}>
            <Gauge size={14} /> {t('ctx_speed_limit') || 'Özel Hız Sınırı Belirle...'}
          </div>

          <div className="dn-ctx-sep" />

          {queues && queues.length > 1 && (
            <>
              <div className="dn-ctx-item" style={{ cursor: 'default', opacity: 0.7, fontSize: '11px', padding: '4px 14px' }}>
                {t('ctx_move_to_queue') || 'Kuyruğa Taşı'}
              </div>
              <div style={{ display: 'flex', flexDirection: 'column', gap: '3px', padding: '0 14px 6px' }}>
                {queues.map(q => (
                  <button
                    key={q.id}
                    className={`btn ${(menu.item.queueId || 'main') === q.id ? 'btn-primary' : 'btn-secondary'}`}
                    style={{ padding: '3px 8px', fontSize: '11px', textAlign: 'left', display: 'flex', justifyContent: 'space-between' }}
                    onClick={() => run(onMoveToQueue, menu.item.id, q.id)}
                  >
                    <span>{queueLabel(t, q)}</span>
                    {(menu.item.queueId || 'main') === q.id && <span>✓</span>}
                  </button>
                ))}
              </div>
              <div className="dn-ctx-sep" />
            </>
          )}

          {/* Kuyruk Sıralaması */}
          <div className="dn-ctx-item" onClick={() => run(handleMoveDownload, menu.item.id, 'up')}>
            <ArrowUp size={14} /> {t('ctx_move_up') || 'Kuyrukta Yukarı Taşı'}
          </div>
          <div className="dn-ctx-item" onClick={() => run(handleMoveDownload, menu.item.id, 'down')}>
            <ArrowDown size={14} /> {t('ctx_move_down') || 'Kuyrukta Aşağı Taşı'}
          </div>
          <div className="dn-ctx-item" onClick={() => run(handleMoveDownload, menu.item.id, 'top')}>
            <ChevronsUp size={14} /> {t('ctx_move_top') || 'En Başa Al'}
          </div>
          <div className="dn-ctx-item" onClick={() => run(handleMoveDownload, menu.item.id, 'bottom')}>
            <ChevronsDown size={14} /> {t('ctx_move_bottom') || 'En Sona Al'}
          </div>

          <div className="dn-ctx-sep" />

          <div className="dn-ctx-item" style={{ cursor: 'default', opacity: 0.7, fontSize: '11px', padding: '4px 14px' }}>
            {t('ctx_priority')}
          </div>
          <div style={{ display: 'flex', gap: '4px', padding: '0 14px 6px' }}>
            {[['high', t('pri_high')], ['normal', t('pri_normal')], ['low', t('pri_low')]].map(([val, label]) => (
              <button
                key={val}
                className={`btn ${(menu.item.priority || 'normal') === val ? 'btn-primary' : 'btn-secondary'}`}
                style={{ padding: '3px 8px', fontSize: '11px', flex: 1 }}
                onClick={() => run(onSetPriority, menu.item.id, val)}
              >
                {label}
              </button>
            ))}
          </div>

          <div className="dn-ctx-sep" />

          <div className="dn-ctx-item" onClick={() => run(onCopyUrl, menu.item)}>
            <Link2 size={14} /> {t('ctx_copy_url')}
          </div>
          <div className="dn-ctx-item" onClick={() => run(onInspectChunks, menu.item)}>
            <Layers size={14} /> {t('ctx_chunks')}
          </div>
          <div className="dn-ctx-item" onClick={() => run(onShowProperties, menu.item)}>
            <Info size={14} /> {t('ctx_properties')}
          </div>

          <div className="dn-ctx-sep" />

          <div className="dn-ctx-item dn-ctx-danger" onClick={() => run(onDelete, menu.item.id, false)}>
            <XCircle size={14} /> {t('ctx_remove')}
          </div>
          <div className="dn-ctx-item dn-ctx-danger" onClick={() => run(onDelete, menu.item.id, true)}>
            <Trash2 size={14} /> {t('ctx_delete_file')}
          </div>
        </div>
      ), document.body)}

      <RefreshUrlModal
        isOpen={!!refreshingItem}
        onClose={() => setRefreshingItem(null)}
        download={refreshingItem}
        onRefreshUrl={handleRefreshUrlSubmit}
      />

      {speedLimitTarget && (
        <div className="modal-overlay" onClick={() => setSpeedLimitTarget(null)}>
          <div className="modal-box" style={{ maxWidth: '400px', width: '92%' }} onClick={(e) => e.stopPropagation()}>
            <div className="modal-header">
              <div className="modal-title" style={{ display: 'flex', alignItems: 'center', gap: '6px' }}>
                <Gauge size={18} color="var(--accent)" />
                <span>{t('speed_limit_title') || 'İndirme Hız Sınırı'}</span>
              </div>
              <button className="btn btn-ghost btn-icon" onClick={() => setSpeedLimitTarget(null)}>×</button>
            </div>
            <div className="modal-body" style={{ padding: '16px' }}>
              <p style={{ margin: '0 0 10px', fontSize: '12px', color: 'var(--text-muted)' }}>
                <strong>{speedLimitTarget.filename}</strong> {t('speed_limit_desc') || 'için özel hız sınırı belirleyin (0 = sınırsız):'}
              </p>
              <div style={{ display: 'flex', gap: '8px', alignItems: 'center' }}>
                <input
                  type="number"
                  className="form-input"
                  style={{ flex: 1 }}
                  placeholder="0"
                  defaultValue={speedLimitTarget.speedLimitKbps || 0}
                  id="custom-speed-limit-input"
                  min={0}
                  step={50}
                  autoFocus
                />
                <span style={{ fontSize: '13px', fontWeight: 600 }}>KB/s</span>
              </div>
            </div>
            <div className="modal-footer" style={{ display: 'flex', justifyContent: 'flex-end', gap: '8px', padding: '10px 16px' }}>
              <button type="button" className="btn btn-secondary" onClick={() => setSpeedLimitTarget(null)}>
                {t('btn_cancel')}
              </button>
              <button
                type="button"
                className="btn btn-primary"
                onClick={async () => {
                  const val = document.getElementById('custom-speed-limit-input')?.value;
                  const kbps = Math.max(0, parseInt(val, 10) || 0);
                  try {
                    await fetch(`/api/download/${speedLimitTarget.id}/speed-limit`, {
                      method: 'POST',
                      headers: { 'Content-Type': 'application/json' },
                      body: JSON.stringify({ speedLimitKbps: kbps })
                    });
                  } catch (e) {
                    console.error('Failed to set speed limit:', e);
                  }
                  setSpeedLimitTarget(null);
                }}
              >
                {t('btn_save')}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
    </>
  );
}

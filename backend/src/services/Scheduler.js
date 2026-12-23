// Zamanlayıcı: belirlenen saatte kuyruğu başlatır, belirlenen saatte duraklatır.
// Dakikada bir kontrol eder; aynı olayı gün içinde tekrar tetiklemez.
import storageService from './StorageService.js';
import queueManager from './QueueManager.js';

let timer = null;
let lastFired = { start: '', stop: '' }; // "YYYY-MM-DD HH:MM" damgası

const MINUTE = 60 * 1000;
const STOP_GRACE = 3 * MINUTE; // durdurma saati kaçırıldıysa (uyku) geç kapatma yapma

function parseHHMM(timeStr) {
  if (!timeStr || typeof timeStr !== 'string') return -1;
  const parts = timeStr.split(':').map(Number);
  if (parts.length < 2 || isNaN(parts[0]) || isNaN(parts[1])) return -1;
  return parts[0] * 60 + parts[1];
}

function dayKey(d) {
  return `${d.getFullYear()}-${d.getMonth() + 1}-${d.getDate()}`;
}

/**
 * Bugün ve dün başlayan çalışma aralıklarına göre şu an ne yapılmalı?
 *
 * Aralık, BAŞLADIĞI güne aittir: "yalnız Cuma 23:00–06:00" Cumartesi 06:00'da
 * durur. Eskiden durdurma için Cumartesi'nin de seçili olması gerekiyordu ve
 * indirmeler sabah durmuyordu. Başlangıç, aralık boyunca geçerlidir: uygulama
 * (veya bilgisayar) başlangıç saatinden sonra açıldıysa da kuyruk başlar.
 */
export function dueEvents(plan, now) {
  const startMin = parseHHMM(plan.startTime);
  const stopMin = parseHHMM(plan.stopTime);
  const days = (Array.isArray(plan.days) ? plan.days : [0, 1, 2, 3, 4, 5, 6]).map(Number);
  const overnight = startMin >= 0 && stopMin >= 0 && stopMin <= startMin;
  const due = {};

  for (const offset of [-1, 0]) {
    const day = new Date(now.getFullYear(), now.getMonth(), now.getDate() + offset);
    if (!days.includes(day.getDay())) continue;
    const at = (minutes, extraDays = 0) =>
      new Date(day.getFullYear(), day.getMonth(), day.getDate() + extraDays, 0, minutes);
    const startAt = startMin >= 0 ? at(startMin) : null;
    const stopAt = stopMin >= 0 ? at(stopMin, overnight ? 1 : 0) : null;

    if (startAt && now >= startAt && now < (stopAt || new Date(startAt.getTime() + STOP_GRACE))) {
      due.start = `${dayKey(day)} ${plan.startTime}`;
    }
    if (stopAt && now >= stopAt && now < new Date(stopAt.getTime() + STOP_GRACE)) {
      due.stop = `${dayKey(day)} ${plan.stopTime}`;
    }
  }
  return due;
}

function tick(onEvent) {
  const s = storageService.settings;
  const queues = storageService.getQueues();
  const now = new Date();

  // 1. Global / Legacy Scheduler
  if (s.schedulerEnabled) {
    const due = dueEvents({ startTime: s.scheduleStartTime, stopTime: s.scheduleStopTime, days: s.scheduleDays }, now);
    if (due.start && lastFired.start !== due.start) {
      lastFired.start = due.start;
      try { queueManager.startAll(); } catch (e) { /* ignore */ }
      if (onEvent) onEvent('start');
    }
    if (due.stop && lastFired.stop !== due.stop) {
      lastFired.stop = due.stop;
      try { queueManager.pauseAll(); } catch (e) { /* ignore */ }
      const afterAction = s.schedulerAfterStop || 'nothing';
      if (onEvent) onEvent('stop', afterAction);
    }
  }

  // 2. Per-Queue Independent Schedulers
  if (Array.isArray(queues)) {
    queues.forEach((q) => {
      if (!q.schedulerEnabled) return;
      const qKey = `queue_${q.id}`;
      if (!lastFired[qKey]) lastFired[qKey] = { start: '', stop: '' };
      const due = dueEvents(q, now);

      if (due.start && lastFired[qKey].start !== due.start) {
        lastFired[qKey].start = due.start;
        try { queueManager.startQueue(q.id); } catch (e) { /* ignore */ }
        if (onEvent) onEvent('start', null, q.id);
      }
      if (due.stop && lastFired[qKey].stop !== due.stop) {
        lastFired[qKey].stop = due.stop;
        try { queueManager.pauseQueue(q.id); } catch (e) { /* ignore */ }
        if (q.afterStop && q.afterStop !== 'nothing') {
          if (onEvent) onEvent('stop', q.afterStop, q.id);
        }
      }
    });
  }
}

export function startScheduler(onEvent) {
  if (timer) clearInterval(timer);
  timer = setInterval(() => tick(onEvent), 30 * 1000); // 30 sn'de bir kontrol
  tick(onEvent);
}

export function stopScheduler() {
  if (timer) clearInterval(timer);
  timer = null;
}

// Arayüzde "sıradaki çalışma" bilgisini göstermek için
export function schedulerStatus() {
  const s = storageService.settings;
  return {
    enabled: !!s.schedulerEnabled,
    startTime: s.scheduleStartTime || '',
    stopTime: s.scheduleStopTime || '',
    days: s.scheduleDays || [],
    lastFired
  };
}

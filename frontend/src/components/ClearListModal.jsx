import React, { useState, useEffect } from 'react';
import { ListX } from 'lucide-react';
import { useT } from '../i18n';

// "Listeyi Temizle": tamamlanan kayıtları ya da yalnız dosyası artık yerinde
// olmayanları listeden kaldırır. Diskteki dosyalara dokunmaz.
export default function ClearListModal({ isOpen, onClose }) {
  const { t } = useT();
  const [counts, setCounts] = useState(null); // { completed, missing }
  const [scope, setScope] = useState('missing');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  useEffect(() => {
    if (!isOpen) return;
    let ignore = false;
    setCounts(null);
    setError('');
    fetch('/api/downloads/clearable')
      .then((res) => res.json())
      .then((data) => {
        if (ignore) return;
        setCounts(data);
        setScope(data.missing > 0 ? 'missing' : 'completed');
      })
      .catch((err) => { if (!ignore) setError(err.message); });
    return () => { ignore = true; };
  }, [isOpen]);

  if (!isOpen) return null;

  const handleClear = async () => {
    setBusy(true);
    setError('');
    try {
      const res = await fetch('/api/downloads/clear', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ scope })
      });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      onClose();
    } catch (err) {
      setError(err.message);
    } finally {
      setBusy(false);
    }
  };

  const options = [['missing', 'clear_missing'], ['completed', 'clear_completed']];

  return (
    <div className="modal-overlay" onClick={onClose}>
      <div className="modal-box" style={{ maxWidth: '460px' }} onClick={(e) => e.stopPropagation()}>
        <div className="modal-header">
          <div className="modal-title" style={{ display: 'flex', alignItems: 'center', gap: '8px' }}>
            <ListX size={20} color="var(--primary-2)" />
            <span>{t('clear_title')}</span>
          </div>
          <button className="btn btn-ghost btn-icon" onClick={onClose}>×</button>
        </div>
        <div className="modal-body">
          {options.map(([value, key]) => (
            <label key={value} className="dn-check" style={{ marginBottom: '10px' }}>
              <input
                type="radio"
                name="clear-scope"
                checked={scope === value}
                disabled={!counts || counts[value] === 0}
                onChange={() => setScope(value)}
              />
              <span>{t(key)} <strong>({counts ? counts[value] : '…'})</strong></span>
            </label>
          ))}
          <div style={{ fontSize: '0.78rem', color: 'var(--text-dark)' }}>{t('clear_note')}</div>
          {error && <div style={{ fontSize: '0.78rem', color: 'var(--danger)', marginTop: '8px' }}>{error}</div>}
        </div>
        <div className="modal-footer">
          <button className="btn btn-secondary" onClick={onClose}>{t('btn_cancel')}</button>
          <button className="btn btn-danger" onClick={handleClear} disabled={busy || !counts || counts[scope] === 0}>
            {t('clear_btn')}
          </button>
        </div>
      </div>
    </div>
  );
}

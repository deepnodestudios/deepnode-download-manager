//! Hız sınırlayıcı: inen her bayt borç yazar, borç sınır hızında erir. Borç varken sınıra bağlı tüm
//! bağlantılar bekler; böylece ortalama hız parça sayısından bağımsız olarak ayara eşitlenir.

use std::time::{Duration, Instant};

use parking_lot::Mutex;

pub struct Limiter {
    state: Mutex<(f64, Instant)>,
}

impl Default for Limiter {
    fn default() -> Self {
        Self { state: Mutex::new((0.0, Instant::now())) }
    }
}

impl Limiter {
    /// Sınır (bayt/sn; 0 = yok) her seferinde yeniden okunur: ayar değişince hemen uyulur.
    pub fn consume(&self, bytes: usize, limit: f64) {
        let mut state = self.state.lock();
        if limit <= 0.0 {
            state.0 = 0.0;
            return;
        }
        Self::decay(&mut state, limit);
        state.0 += bytes as f64;
    }

    /// Yeni veri okumadan önce ne kadar beklenmeli?
    pub fn delay(&self, limit: f64) -> Option<Duration> {
        if limit <= 0.0 {
            return None;
        }
        let mut state = self.state.lock();
        Self::decay(&mut state, limit);
        // En çok 1 sn uyu: bu sırada sınır değişirse hemen etki etsin
        (state.0 > 0.0).then(|| Duration::from_secs_f64((state.0 / limit).clamp(0.001, 1.0)))
    }

    /// En çok 100 ms'lik alacak birikir: zamanlayıcının gecikmesi böyle telafi edilir.
    fn decay(state: &mut (f64, Instant), limit: f64) {
        let now = Instant::now();
        state.0 = (state.0 - now.duration_since(state.1).as_secs_f64() * limit).max(-limit * 0.1);
        state.1 = now;
    }

    pub fn reset(&self) {
        self.state.lock().0 = 0.0;
    }
}

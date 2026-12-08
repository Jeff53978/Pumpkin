use std::sync::{
    Mutex,
    atomic::{AtomicI64, Ordering},
};

use pumpkin_util::math::position::BlockPos;
use rustc_hash::FxHashSet;

use crate::tick::{MAX_TICK_DELAY, OrderedTick, ScheduledTick};

/// Holds a chunk's scheduled ticks by the game time they fire at, like vanilla `LevelChunkTicks`.
pub struct ChunkTickScheduler<T> {
    inner: Mutex<Option<Box<ChunkTickSchedulerInner<T>>>>,
    /// Game time of the last `step_tick`, `i64::MIN` before the first one.
    last_step: AtomicI64,
    /// Latest game time this scheduler has seen; saved delays count from it.
    last_time: AtomicI64,
}

struct ChunkTickSchedulerInner<T> {
    tick_queue: [Vec<OrderedTick<T>>; MAX_TICK_DELAY],
    queued_ticks: FxHashSet<(BlockPos, T)>,
    /// Ticks read from disk still hold their saved delay in `trigger` until a game time is known.
    relative: bool,
}

impl<T> ChunkTickSchedulerInner<T> {
    fn new() -> Box<Self> {
        Box::new(Self {
            tick_queue: std::array::from_fn(|_| Vec::new()),
            queued_ticks: FxHashSet::default(),
            relative: false,
        })
    }

    /// Vanilla loads a saved tick as `gameTime + t`.
    fn rebase(&mut self, game_time: i64) {
        if !self.relative {
            return;
        }
        self.relative = false;
        let ticks: Vec<OrderedTick<T>> = self
            .tick_queue
            .iter_mut()
            .flat_map(std::mem::take)
            .collect();
        for mut tick in ticks {
            tick.trigger += game_time;
            self.tick_queue[slot(tick.trigger)].push(tick);
        }
    }
}

const fn slot(time: i64) -> usize {
    time.rem_euclid(MAX_TICK_DELAY as i64) as usize
}

impl<'a, T: std::hash::Hash + Eq> ChunkTickScheduler<&'a T> {
    /// Takes every tick due at `game_time`, as vanilla `LevelTicks.tick` does.
    pub fn step_tick(&self, game_time: i64) -> Vec<OrderedTick<&'a T>> {
        let last = self.last_step.swap(game_time, Ordering::SeqCst);
        self.last_time.fetch_max(game_time, Ordering::SeqCst);

        let mut inner_guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(inner) = inner_guard.as_mut() else {
            return Vec::new();
        };
        inner.rebase(game_time);

        let mut res = Vec::new();
        let mut take_due = |queue: &mut Vec<OrderedTick<&'a T>>| {
            if queue.iter().all(|tick| tick.trigger <= game_time) {
                res.append(queue);
            } else {
                let (due, later): (Vec<_>, Vec<_>) = std::mem::take(queue)
                    .into_iter()
                    .partition(|tick| tick.trigger <= game_time);
                *queue = later;
                res.extend(due);
            }
        };
        if last == i64::MIN || game_time <= last || game_time - last >= MAX_TICK_DELAY as i64 {
            for queue in &mut inner.tick_queue {
                take_due(queue);
            }
        } else {
            for time in last + 1..=game_time {
                take_due(&mut inner.tick_queue[slot(time)]);
            }
        }

        if !res.is_empty() {
            for next_tick in &res {
                inner
                    .queued_ticks
                    .remove(&(next_tick.position, next_tick.value));
            }
            if inner.queued_ticks.is_empty() {
                *inner_guard = None;
            }
        }
        res
    }

    /// Schedules `tick` to fire at `game_time + delay`, as vanilla `scheduleTick` does.
    pub fn schedule_tick(&self, tick: &ScheduledTick<&'a T>, sub_tick_order: u64, game_time: i64) {
        self.last_time.fetch_max(game_time, Ordering::SeqCst);
        let last_step = self.last_step.load(Ordering::SeqCst);
        let mut inner_guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let inner = inner_guard.get_or_insert_with(ChunkTickSchedulerInner::new);
        inner.rebase(game_time);

        if inner.queued_ticks.insert((tick.position, tick.value)) {
            let trigger = game_time + i64::from(tick.delay);
            // A tick already due once this chunk has stepped waits for its next step.
            let queue_time = if last_step == i64::MIN {
                trigger
            } else {
                trigger.max(last_step + 1)
            };
            inner.tick_queue[slot(queue_time)].push(OrderedTick {
                trigger,
                priority: tick.priority,
                sub_tick_order,
                position: tick.position,
                value: tick.value,
            });
        }
    }

    pub fn is_scheduled(&self, pos: BlockPos, value: &T) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|inner| inner.queued_ticks.contains(&(pos, value)))
    }

    pub fn clear_area(&self, min: &BlockPos, max: &BlockPos) {
        let mut inner_guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(inner) = inner_guard.as_mut() else {
            return;
        };

        let contains = |position: &BlockPos| {
            position.0.x >= min.0.x
                && position.0.x < max.0.x
                && position.0.y >= min.0.y
                && position.0.y < max.0.y
                && position.0.z >= min.0.z
                && position.0.z < max.0.z
        };

        for queue in &mut inner.tick_queue {
            queue.retain(|tick| !contains(&tick.position));
        }
        inner
            .queued_ticks
            .retain(|(position, _)| !contains(position));
        let became_empty = inner.queued_ticks.is_empty();

        if became_empty {
            *inner_guard = None;
        }
    }

    pub fn has_ticks(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|inner| !inner.queued_ticks.is_empty())
    }

    /// Ticks with their delay from the latest game time, which vanilla saves as `t`.
    #[must_use]
    pub fn to_vec(&self) -> Vec<ScheduledTick<&'a T>> {
        let now = self.last_time.load(Ordering::SeqCst);
        let inner_guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(inner) = inner_guard.as_ref() else {
            return Vec::new();
        };
        let base = if inner.relative || now == i64::MIN {
            0
        } else {
            now
        };

        let mut ticks: Vec<&OrderedTick<&'a T>> = inner.tick_queue.iter().flatten().collect();
        ticks.sort_unstable();
        ticks
            .into_iter()
            .map(|x| ScheduledTick {
                delay: (x.trigger - base).clamp(0, i64::from(u8::MAX)) as u8,
                priority: x.priority,
                position: x.position,
                value: x.value,
            })
            .collect()
    }
}

impl<'a, T: std::hash::Hash + Eq + 'static> FromIterator<ScheduledTick<&'a T>>
    for ChunkTickScheduler<&'a T>
{
    /// Builds a scheduler from saved ticks; their delays become game times on first use.
    fn from_iter<I: IntoIterator<Item = ScheduledTick<&'a T>>>(iter: I) -> Self {
        let scheduler = Self::default();
        let mut inner = ChunkTickSchedulerInner::new();
        inner.relative = true;
        for tick in iter {
            if inner.queued_ticks.insert((tick.position, tick.value)) {
                let trigger = i64::from(tick.delay);
                inner.tick_queue[slot(trigger)].push(OrderedTick {
                    trigger,
                    priority: tick.priority,
                    sub_tick_order: 0,
                    position: tick.position,
                    value: tick.value,
                });
            }
        }
        if !inner.queued_ticks.is_empty() {
            *scheduler
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(inner);
        }
        scheduler
    }
}

impl<T> Default for ChunkTickScheduler<T> {
    fn default() -> Self {
        Self {
            inner: Mutex::new(None),
            last_step: AtomicI64::new(i64::MIN),
            last_time: AtomicI64::new(i64::MIN),
        }
    }
}

// the build includes the production entry point in a separate, nonactivating benchmark bundle.
#import <AppKit/AppKit.h>
#import <QuartzCore/QuartzCore.h>
#import <libproc.h>

@interface NSWindow (TMFrameBench)
- (void)tmShowBehindWindows:(id)sender;
@end

#define makeKeyAndOrderFront tmShowBehindWindows
#define NSApplicationActivationPolicyRegular NSApplicationActivationPolicyAccessory
#define main tmHostMain
#include TM_MAC_HOST
#undef main
#undef NSApplicationActivationPolicyRegular
#undef makeKeyAndOrderFront

static double enteredMain;

int main(int argc, const char* argv[]) {
  enteredMain = CACurrentMediaTime();
  return tmHostMain(argc, argv);
}

static bool hasChatContent(NSView* view) {
  if (view.hiddenOrHasHiddenAncestor || NSIsEmptyRect(view.visibleRect)) return false;
  if ([view isKindOfClass:NSScrollView.class]) {
    NSScrollView* scroll = (NSScrollView*)view;
    const NSRect frame = [view convertRect:view.bounds toView:nil];
    if (NSMinX(frame) >= 200 && scroll.documentView && scroll.documentView.frame.size.height > 120) {
      return true;
    }
  }
  for (NSView* child in view.subviews) if (hasChatContent(child)) return true;
  return false;
}

static bool hasSessionCell(NSView* view) {
  if (view.hiddenOrHasHiddenAncestor || NSIsEmptyRect(view.visibleRect)) return false;
  NSString* label = view.accessibilityLabel;
  if ([label containsString:@" ("] && [label containsString:@")"]) return true;
  if ([view isKindOfClass:NSTableView.class]) {
    NSTableView* table = (NSTableView*)view;
    if (table.numberOfRows >= 2 && [table viewAtColumn:0 row:0 makeIfNecessary:NO] != nil) return true;
  }
  for (NSView* child in view.subviews) if (hasSessionCell(child)) return true;
  return false;
}

// every view under view, and the views inside table cells with how many cells held them
static NSUInteger countViews(NSView* view, NSUInteger* cells, NSUInteger* cellViews) {
  NSUInteger total = 1;
  for (NSView* child in view.subviews) total += countViews(child, cells, cellViews);
  if ([view isKindOfClass:NSTableCellView.class]) {
    ++*cells;
    *cellViews += total - 1;
  }
  return total;
}

// the largest visible scroll view on one side of the sidebar's trailing edge
static NSScrollView* benchScrollView(NSView* view, bool sidebar, NSScrollView* best) {
  if (view.hiddenOrHasHiddenAncestor) return best;
  if ([view isKindOfClass:NSScrollView.class]) {
    NSScrollView* scroll = (NSScrollView*)view;
    const NSRect frame = [view convertRect:view.bounds toView:nil];
    const bool range = scroll.documentView.frame.size.height > scroll.contentView.bounds.size.height + 200;
    if (range && (NSMinX(frame) < 200) == sidebar && (!best || frame.size.height > best.frame.size.height)) best = scroll;
  }
  for (NSView* child in view.subviews) best = benchScrollView(child, sidebar, best);
  return best;
}

static NSTableView* benchSidebarTable(NSView* view) {
  if (view.hiddenOrHasHiddenAncestor) return nil;
  if ([view isKindOfClass:NSTableView.class]) {
    NSTableView* table = (NSTableView*)view;
    const NSRect frame = [view convertRect:view.bounds toView:nil];
    if (NSMinX(frame) < 200 && table.numberOfRows >= 2) return table;
  }
  for (NSView* child in view.subviews) {
    if (NSTableView* found = benchSidebarTable(child)) return found;
  }
  return nil;
}

static NSSplitView* benchSplitView(NSView* view) {
  if (view.hiddenOrHasHiddenAncestor) return nil;
  if ([view isKindOfClass:NSSplitView.class]) {
    NSSplitView* split = (NSSplitView*)view;
    if (split.vertical && split.arrangedSubviews.count >= 2) return split;
  }
  for (NSView* child in view.subviews) {
    if (NSSplitView* found = benchSplitView(child)) return found;
  }
  return nil;
}

static NSSplitViewController* benchSplitController(NSViewController* vc) {
  if (!vc) return nil;
  if ([vc isKindOfClass:NSSplitViewController.class]) {
    NSSplitViewController* split = (NSSplitViewController*)vc;
    if (split.splitViewItems.count >= 2) return split;
  }
  for (NSViewController* child in vc.childViewControllers) {
    if (NSSplitViewController* found = benchSplitController(child)) return found;
  }
  return nil;
}

static NSView* benchDetailPane(NSWindow* window) {
  if (NSSplitView* split = benchSplitView(window.contentView)) {
    return split.arrangedSubviews.lastObject;
  }
  return benchScrollView(window.contentView, false, nil) ?: window.contentView;
}

static NSArray<NSNumber*>* selectableSessionRows(NSTableView* table) {
  NSMutableArray<NSNumber*>* rows = [NSMutableArray array];
  id<NSTableViewDelegate> delegate = table.delegate;
  const NSInteger total = table.numberOfRows;
  for (NSInteger r = 0; r < total && rows.count < 12; ++r) {
    if ([delegate respondsToSelector:@selector(tableView:isGroupRow:)] && [delegate tableView:table isGroupRow:r]) continue;
    if ([delegate respondsToSelector:@selector(tableView:shouldSelectRow:)] && ![delegate tableView:table shouldSelectRow:r]) continue;
    [rows addObject:@(r)];
  }
  return rows;
}

static void collectOverviewRows(id node, NSWindow* window, NSView* root, NSRect sidebarClipInWin,
    NSHashTable* visited, NSMutableArray<NSValue*>* points) {
  if (!node || [visited containsObject:node]) return;
  [visited addObject:node];
  if ([node isKindOfClass:NSView.class] && ((NSView*)node).hiddenOrHasHiddenAncestor) return;
  NSString* ident = [node respondsToSelector:@selector(accessibilityIdentifier)] ? [node accessibilityIdentifier] : nil;
  NSString* label = [node respondsToSelector:@selector(accessibilityLabel)] ? [node accessibilityLabel] : nil;
  const BOOL isRow = [ident hasPrefix:@"overview-row:"] || ([label containsString:@" ("] && [label containsString:@")"]);
  if (isRow && [node respondsToSelector:@selector(accessibilityFrame)]) {
    const NSRect winRect = [window convertRectFromScreen:[node accessibilityFrame]];
    const NSPoint center = NSMakePoint(NSMidX(winRect), NSMidY(winRect));
    if (!NSIsEmptyRect(winRect) && NSHeight(winRect) >= 16 && NSHeight(winRect) <= 120 && NSPointInRect(center, sidebarClipInWin)) {
      const NSPoint rootPt = [root convertPoint:center fromView:nil];
      BOOL duplicate = NO;
      for (NSValue* existing in points) {
        if (fabs(existing.pointValue.y - rootPt.y) < 4.0) { duplicate = YES; break; }
      }
      if (!duplicate) [points addObject:[NSValue valueWithPoint:rootPt]];
      return;
    }
  }
  if ([node respondsToSelector:@selector(accessibilityChildren)]) {
    for (id child in [node accessibilityChildren])
      collectOverviewRows(child, window, root, sidebarClipInWin, visited, points);
  }
  if ([node isKindOfClass:NSView.class]) {
    for (NSView* child in ((NSView*)node).subviews)
      collectOverviewRows(child, window, root, sidebarClipInWin, visited, points);
  }
}

static NSArray<NSValue*>* benchSidebarScrubPoints(NSWindow* window) {
  if (![window isKindOfClass:PeachMacWindow.class]) return @[];
  PeachMacRoot* root = ((PeachMacWindow*)window).root;
  if (!root) return @[];
  NSSplitView* split = benchSplitView(window.contentView);
  NSView* sidebar = split ? split.arrangedSubviews.firstObject : window.contentView;
  if (!sidebar || sidebar.hiddenOrHasHiddenAncestor) return @[];
  NSRect clip = [sidebar convertRect:sidebar.visibleRect toView:nil];
  if (!split && NSWidth(clip) > 260) clip.size.width = 260;
  // stay clear of top/bottom clip edges so pointer hits land squarely on visible rows
  clip = NSInsetRect(clip, 0, 4);
  if (NSIsEmptyRect(clip)) return @[];
  NSMutableArray<NSValue*>* points = [NSMutableArray array];
  NSHashTable* visited = [NSHashTable hashTableWithOptions:NSPointerFunctionsObjectPointerPersonality];
  collectOverviewRows(sidebar, window, root, clip, visited, points);
  [points sortUsingComparator:^NSComparisonResult(NSValue* a, NSValue* b) {
    const CGFloat ya = a.pointValue.y, yb = b.pointValue.y;
    return ya < yb ? NSOrderedAscending : ya > yb ? NSOrderedDescending : NSOrderedSame;
  }];
  return points.count > 12 ? [points subarrayWithRange:NSMakeRange(0, 12)] : points;
}

@interface TMFrameBench : NSObject
+ (void)start:(NSWindow*)window;
@end

@implementation NSWindow (TMFrameBench)
- (void)tmShowBehindWindows:(id)sender {
  // an occluded window stops presenting, so scroll/scrub/open-close runs show without activating
  NSUserDefaults* defaults = NSUserDefaults.standardUserDefaults;
  if ([defaults stringForKey:@"TMBenchScroll"] || [defaults stringForKey:@"TMBenchMode"]) [self orderFrontRegardless];
  else {
    self.level = NSNormalWindowLevel - 1;
    [self orderBack:nil];
  }
  if ([self isKindOfClass:PeachMacWindow.class] && [((PeachMacWindow*)self).windowId isEqual:@"main"]) {
    [TMFrameBench start:self];
  }
}
@end

@implementation TMFrameBench {
  CADisplayLink* _link;
  __weak NSWindow* _window;
  NSRect _initial;
  double _birth, _ready, _chatReady, _start, _last, _idleLast;
  NSUInteger _idleMisses;
  NSUInteger _ticks;
  NSScrollView* _scroll;
  NSTableView* _sidebarTable;
  NSArray<NSNumber*>* _scrubRows;
  NSArray<NSValue*>* _scrubPoints;
  BOOL _scrubPointerDown;
  NSInteger _lastScrubRow;
  NSUInteger _scrubIndex;
  double _nextActionAt;
  NSSplitViewController* _splitController;
  NSUInteger _toggleCount;
  double _carry;
}

+ (void)start:(NSWindow*)window {
  static TMFrameBench* bench;
  if (bench) return;
  bench = [TMFrameBench new];
  bench->_window = window;
  bench->_initial = window.frame;
  struct proc_bsdinfo info = {};
  if (proc_pidinfo(getpid(), PROC_PIDTBSDINFO, 0, &info, sizeof(info)) != sizeof(info)) abort();
  bench->_birth = info.pbi_start_tvsec + info.pbi_start_tvusec / 1000000.0;
  const double now = CACurrentMediaTime();
  printf("{\"mainMs\":%.3f,\"windowMs\":%.3f,\"windowHasSidebar\":%s,\"windowHasChat\":%s}\n",
    (NSDate.date.timeIntervalSince1970 - bench->_birth - (now - enteredMain)) * 1000,
    (NSDate.date.timeIntervalSince1970 - bench->_birth) * 1000,
    hasSessionCell(window.contentView) ? "true" : "false",
    hasChatContent(window.contentView) ? "true" : "false");
  bench->_link = [window displayLinkWithTarget:bench selector:@selector(tick:)];
  double rate = window.screen.maximumFramesPerSecond;
  bench->_link.preferredFrameRateRange = CAFrameRateRangeMake(rate, rate, rate);
  [bench->_link addToRunLoop:NSRunLoop.mainRunLoop forMode:NSRunLoopCommonModes];
}

- (void)tick:(CADisplayLink*)link {
  if (NSApp.active || _window.keyWindow) {
    fprintf(stderr, "benchmark window acquired focus\n");
    exit(3);
  }
  if (!_chatReady && hasChatContent(_window.contentView)) {
    _chatReady = link.timestamp;
    printf("{\"chatContentMs\":%.3f}\n", (NSDate.date.timeIntervalSince1970 - _birth) * 1000);
    fflush(stdout);
  }
  if (!_ready) {
    if (!hasSessionCell(_window.contentView)) {
      if (NSDate.date.timeIntervalSince1970 - _birth > 12) {
        fprintf(stderr, "no visible session cell within 12 seconds\n");
        exit(2);
      }
      return;
    }
    _ready = link.timestamp;
    printf("{\"contentMs\":%.3f}\n", (NSDate.date.timeIntervalSince1970 - _birth) * 1000);
    fflush(stdout);
    const NSInteger width = [NSUserDefaults.standardUserDefaults integerForKey:@"TMResizeWidth"];
    if (width > 0) {
      _initial.size.width = std::clamp<CGFloat>(width, _window.minSize.width, _window.screen.visibleFrame.size.width);
      [_window setFrame:_initial display:NO];
      _initial = _window.frame;
    }
    return;
  }
  const double budget = link.targetTimestamp - link.timestamp;
  if (link.timestamp - _ready < 2.0) {
    if (_idleLast && budget > 0) _idleMisses += std::max(0L, lround((link.timestamp - _idleLast) / budget) - 1);
    _idleLast = link.timestamp;
    return;
  }
  NSString* scrollMode = [NSUserDefaults.standardUserDefaults stringForKey:@"TMBenchScroll"];
  NSString* benchMode = [NSUserDefaults.standardUserDefaults stringForKey:@"TMBenchMode"];
  if (!_ticks) {
    _start = link.timestamp;
    printf("{\"idleMissedDisplayTicks\":%lu}\n", (unsigned long)_idleMisses);
    if (scrollMode) {
      _scroll = benchScrollView(_window.contentView, [scrollMode isEqual:@"sidebar"], nil);
      if (!_scroll) {
        fprintf(stderr, "no %s scroll view with range\n", scrollMode.UTF8String);
        exit(2);
      }
      NSUInteger rows = 0, rowViews = 0;
      const NSUInteger views = countViews(_window.contentView, &rows, &rowViews);
      printf("{\"windowViews\":%lu,\"cellViews\":%.1f}\n", (unsigned long)views, rows ? double(rowViews) / rows : 0.);
    } else if ([benchMode isEqual:@"scrub"]) {
      _sidebarTable = benchSidebarTable(_window.contentView);
      _scrubRows = _sidebarTable ? selectableSessionRows(_sidebarTable) : nil;
      if (_scrubRows.count < 2) {
        _sidebarTable = nil;
        _scrubRows = nil;
        _scrubPoints = benchSidebarScrubPoints(_window);
        if (_scrubPoints.count < 2) {
          fprintf(stderr, "fewer than 2 selectable sidebar rows found (%lu)\n", (unsigned long)_scrubPoints.count);
          exit(2);
        }
      }
      _scrubPointerDown = NO;
      _lastScrubRow = -1;
      _scrubIndex = 0;
      _nextActionAt = 0;
    } else if ([benchMode isEqual:@"open-close"]) {
      _splitController = benchSplitController(_window.contentViewController);
      if (!_splitController) {
        fprintf(stderr, "no split view controller found for open-close\n");
        exit(2);
      }
      _toggleCount = 0;
      _nextActionAt = 0;
    } else {
      [_window.delegate windowWillStartLiveResize:[NSNotification notificationWithName:NSWindowWillStartLiveResizeNotification object:_window]];
    }
  }
  const double elapsed = link.timestamp - _start;
  if (scrollMode) {
    [self fling:link elapsed:elapsed];
    return;
  }
  if ([benchMode isEqual:@"scrub"]) {
    [self scrub:link elapsed:elapsed];
    return;
  }
  if ([benchMode isEqual:@"open-close"]) {
    [self openClose:link elapsed:elapsed];
    return;
  }
  if (elapsed >= 3) {
    [_link invalidate];
    [_window setFrame:_initial display:NO];
    [_window.delegate windowDidEndLiveResize:[NSNotification notificationWithName:NSWindowDidEndLiveResizeNotification object:_window]];
    printf("{\"finished\":true,\"ticks\":%lu,\"hostTime\":%.6f}\n", (unsigned long)_ticks, link.timestamp);
    fflush(stdout);
    [NSApp terminate:nil];
    return;
  }
  NSRect frame = _initial;
  double wave = (1 - cos(elapsed * 4 * M_PI)) * 0.5;
  frame.size.width -= round(std::min(340., frame.size.width * 0.35) * wave);
  double dy = round(frame.size.height * 0.15 * wave);
  frame.size.height -= dy;
  frame.origin.y += dy;
  const double beforeResize = CACurrentMediaTime();
  [_window setFrame:frame display:NO];
  [_window layoutIfNeeded];
  const double resizeMs = (CACurrentMediaTime() - beforeResize) * 1000;
  NSView* detail = benchDetailPane(_window);
  const NSRect detailRect = [detail convertRect:detail.bounds toView:nil];
  const double windowRight = NSMaxX(_window.contentLayoutRect);
  const double edgeLagPt = fabs(windowRight - NSMaxX(detailRect));
  const double contentWidthLagPt = fabs(_window.contentLayoutRect.size.width - _window.contentView.frame.size.width);
  printf("{\"hostTime\":%.6f,\"t\":%.3f,\"dt\":%.3f,\"budget\":%.3f,\"setFrameMs\":%.3f,\"edgeLagPt\":%.2f,\"contentWidthLagPt\":%.2f,\"width\":%.0f,\"height\":%.0f}\n", link.timestamp, elapsed * 1000,
    _ticks ? (link.timestamp - _last) * 1000 : 0., (link.targetTimestamp - link.timestamp) * 1000,
    resizeMs, edgeLagPt, contentWidthLagPt, _window.frame.size.width, _window.frame.size.height);
  _last = link.timestamp;
  ++_ticks;
}

// fast left-sidebar scrubbing: sweeps down then back up across visible session rows every 140ms.
- (void)scrub:(CADisplayLink*)link elapsed:(double)elapsed {
  const NSUInteger n = _sidebarTable ? _scrubRows.count : _scrubPoints.count;
  const NSUInteger totalSteps = n * 2;
  const double stepInterval = 0.14;
  if (_scrubIndex >= totalSteps && elapsed >= _nextActionAt + 0.3) {
    if (_scrubPointerDown && [_window isKindOfClass:PeachMacWindow.class]) {
      PeachMacRoot* root = ((PeachMacWindow*)_window).root;
      PeachMacRuntime* rt = root.runtime;
      const NSPoint pt = _scrubPoints.firstObject.pointValue;
      peach_input_pointer(rt.core, rt.surface, PEACH_POINTER_UP, 1,
        pt.x + root.coreOrigin.x, pt.y + root.coreOrigin.y, CACurrentMediaTime() * 1000);
      if (rt.wake) rt.wake();
      _scrubPointerDown = NO;
    }
    [_link invalidate];
    printf("{\"finished\":true,\"ticks\":%lu,\"hostTime\":%.6f,\"scrubSteps\":%lu}\n",
      (unsigned long)_ticks, link.timestamp, (unsigned long)_scrubIndex);
    fflush(stdout);
    [NSApp terminate:nil];
    return;
  }
  double scrubMs = 0;
  NSInteger selectedRow = _sidebarTable ? _sidebarTable.selectedRow : _lastScrubRow;
  if (_scrubIndex < totalSteps && elapsed >= _nextActionAt) {
    const NSUInteger idx = _scrubIndex < n ? _scrubIndex : (totalSteps - 1 - _scrubIndex);
    const double before = CACurrentMediaTime();
    if (_sidebarTable) {
      selectedRow = _scrubRows[idx].integerValue;
      [_sidebarTable selectRowIndexes:[NSIndexSet indexSetWithIndex:(NSUInteger)selectedRow] byExtendingSelection:NO];
      [_sidebarTable scrollRowToVisible:selectedRow];
    } else if ([_window isKindOfClass:PeachMacWindow.class]) {
      selectedRow = (NSInteger)idx;
      _lastScrubRow = selectedRow;
      PeachMacRoot* root = ((PeachMacWindow*)_window).root;
      PeachMacRuntime* rt = root.runtime;
      const NSPoint pt = _scrubPoints[idx].pointValue;
      const peach_pointer_phase phase = _scrubPointerDown ? PEACH_POINTER_MOVE : PEACH_POINTER_DOWN;
      _scrubPointerDown = YES;
      peach_input_pointer(rt.core, rt.surface, phase, 1,
        pt.x + root.coreOrigin.x, pt.y + root.coreOrigin.y, CACurrentMediaTime() * 1000);
      if (rt.wake) rt.wake();
    }
    scrubMs = (CACurrentMediaTime() - before) * 1000;
    ++_scrubIndex;
    _nextActionAt = elapsed + stepInterval;
  } else if (_scrubIndex >= totalSteps && _scrubPointerDown && elapsed >= _nextActionAt &&
             [_window isKindOfClass:PeachMacWindow.class]) {
    PeachMacRoot* root = ((PeachMacWindow*)_window).root;
    PeachMacRuntime* rt = root.runtime;
    const NSPoint pt = _scrubPoints.firstObject.pointValue;
    peach_input_pointer(rt.core, rt.surface, PEACH_POINTER_UP, 1,
      pt.x + root.coreOrigin.x, pt.y + root.coreOrigin.y, CACurrentMediaTime() * 1000);
    if (rt.wake) rt.wake();
    _scrubPointerDown = NO;
  }
  const double frameMs = (link.targetTimestamp - link.timestamp) * 1000;
  NSScrollView* detail = benchScrollView(_window.contentView, false, nil);
  const double detailDocH = detail ? detail.documentView.frame.size.height : 0;
  printf("{\"hostTime\":%.6f,\"t\":%.3f,\"dt\":%.3f,\"budget\":%.3f,\"scrubMs\":%.3f,\"row\":%ld,\"detailDocH\":%.0f,\"width\":%.0f}\n",
    link.timestamp, elapsed * 1000, _ticks ? (link.timestamp - _last) * 1000 : 0.,
    frameMs, scrubMs, (long)selectedRow, detailDocH, _window.frame.size.width);
  _last = link.timestamp;
  ++_ticks;
}

// sidebar open/close animations across 6 toggle cycles while measuring display pacing.
- (void)openClose:(CADisplayLink*)link elapsed:(double)elapsed {
  const NSUInteger totalToggles = 6;
  const double toggleInterval = 0.65;
  if (_toggleCount >= totalToggles && elapsed >= _nextActionAt + 0.5) {
    [_link invalidate];
    printf("{\"finished\":true,\"ticks\":%lu,\"hostTime\":%.6f,\"toggles\":%lu}\n",
      (unsigned long)_ticks, link.timestamp, (unsigned long)_toggleCount);
    fflush(stdout);
    [NSApp terminate:nil];
    return;
  }
  double toggleMs = 0;
  if (_toggleCount < totalToggles && elapsed >= _nextActionAt) {
    const double before = CACurrentMediaTime();
    [_splitController toggleSidebar:nil];
    toggleMs = (CACurrentMediaTime() - before) * 1000;
    ++_toggleCount;
    _nextActionAt = elapsed + toggleInterval;
  }
  const double frameMs = (link.targetTimestamp - link.timestamp) * 1000;
  const double sidebarW = _splitController.splitViewItems.firstObject.viewController.view.frame.size.width;
  printf("{\"hostTime\":%.6f,\"t\":%.3f,\"dt\":%.3f,\"budget\":%.3f,\"toggleMs\":%.3f,\"sidebarW\":%.1f,\"width\":%.0f}\n",
    link.timestamp, elapsed * 1000, _ticks ? (link.timestamp - _last) * 1000 : 0.,
    frameMs, toggleMs, sidebarW, _window.frame.size.width);
  _last = link.timestamp;
  ++_ticks;
}

// alternating flings, one precise wheel event per display tick: a finger ramp, then a decaying coast.
// appkit applies only unphased synthetic wheel events, so the gesture carries no phases.
- (void)fling:(CADisplayLink*)link elapsed:(double)elapsed {
  const double period = 1.6, fingerS = 0.22, peak = 3.0, tau = 0.38;
  if (elapsed >= period * 6) {
    [_link invalidate];
    printf("{\"finished\":true,\"ticks\":%lu,\"hostTime\":%.6f}\n", (unsigned long)_ticks, link.timestamp);
    fflush(stdout);
    [NSApp terminate:nil];
    return;
  }
  const int leg = int(elapsed / period);
  const double t = elapsed - leg * period, frameMs = (link.targetTimestamp - link.timestamp) * 1000;
  const double velocity = t < fingerS ? peak * t / fingerS : peak * exp(-(t - fingerS) / tau);
  double scrollMs = 0;
  _carry += (leg % 2 ? 1 : -1) * (velocity < 0.03 ? 0 : velocity) * frameMs;
  if (const int32_t whole = int32_t(_carry)) {
    _carry -= whole;
    CGEventRef cg = CGEventCreateScrollWheelEvent2(nullptr, kCGScrollEventUnitPixel, 1, whole, 0, 0);
    CGEventSetIntegerValueField(cg, kCGScrollWheelEventIsContinuous, 1);
    NSEvent* event = [NSEvent eventWithCGEvent:cg];
    CFRelease(cg);
    const double before = CACurrentMediaTime();
    [_scroll scrollWheel:event];
    scrollMs = (CACurrentMediaTime() - before) * 1000;
  }
  printf("{\"hostTime\":%.6f,\"t\":%.3f,\"dt\":%.3f,\"budget\":%.3f,\"scrollMs\":%.3f,\"offset\":%.1f,\"width\":%.0f}\n", link.timestamp, elapsed * 1000,
    _ticks ? (link.timestamp - _last) * 1000 : 0., frameMs, scrollMs, _scroll.contentView.bounds.origin.y, _window.frame.size.width);
  _last = link.timestamp;
  ++_ticks;
}
@end

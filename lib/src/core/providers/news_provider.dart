import 'dart:convert';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/notices_choice_provider.dart';
import 'package:hollow/src/core/providers/updater_provider.dart';

const kNewsUrl = 'https://anonlisten.com/hollow/releases/news.json';

class NewsPost {
  final String id;
  final String date;
  final String title;
  final String body;

  const NewsPost({
    required this.id,
    required this.date,
    required this.title,
    required this.body,
  });

  factory NewsPost.fromJson(Map<String, dynamic> json) => NewsPost(
        id: json['id'] as String? ?? '',
        date: json['date'] as String? ?? '',
        title: json['title'] as String? ?? '',
        body: json['body'] as String? ?? '',
      );
}

class NewsState {
  final List<NewsPost> posts;
  final bool hasFetched;

  const NewsState({this.posts = const [], this.hasFetched = false});

  NewsState copyWith({List<NewsPost>? posts, bool? hasFetched}) => NewsState(
        posts: posts ?? this.posts,
        hasFetched: hasFetched ?? this.hasFetched,
      );
}

class NewsNotifier extends Notifier<NewsState> {
  @override
  NewsState build() {
    ref.listen(noticesChoiceProvider, (_, choice) {
      if (choice == NoticesChoice.on) {
        _doFetch();
      } else {
        state = const NewsState();
      }
    });
    Future.microtask(() {
      _fetch();
      ref.read(updaterProvider.notifier).checkForUpdates();
    });
    return const NewsState();
  }

  Future<void> _fetch() async {
    if (state.hasFetched) return;
    await _doFetch();
  }

  Future<bool> refresh() async => _doFetch();

  bool get _wanted => ref.read(noticesChoiceProvider) == NoticesChoice.on;

  Future<bool> _doFetch() async {
    if (!_wanted) return false;
    try {
      final bustCache = DateTime.now().millisecondsSinceEpoch;
      // Signed under the `news` feed name: an unsigned or forged copy throws
      // and the posts already shown stay.
      final json = await ref
          .read(signedFeedFetchProvider)('$kNewsUrl?t=$bustCache', 'news');
      // Turned off while the request was out.
      if (!_wanted) return false;
      final list = jsonDecode(json) as List<dynamic>;
      final posts = list
          .map((e) => NewsPost.fromJson(e as Map<String, dynamic>))
          .toList();
      state = state.copyWith(posts: posts, hasFetched: true);
      return true;
    } catch (_) {
      if (_wanted) state = state.copyWith(hasFetched: true);
      return false;
    }
  }
}

final newsProvider =
    NotifierProvider<NewsNotifier, NewsState>(NewsNotifier.new);

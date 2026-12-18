// GENERATED CODE - DO NOT MODIFY BY HAND
// coverage:ignore-file
// ignore_for_file: type=lint, type=warning, deprecated_member_use, deprecated_member_use_from_same_package
// ignore_for_file: unused_element, deprecated_member_use, deprecated_member_use_from_same_package, use_function_type_syntax_for_parameters, unnecessary_const, avoid_init_to_null, invalid_override_different_default_values_named, prefer_expression_function_bodies, annotate_overrides, invalid_annotation_target, unnecessary_question_mark

part of 'storage.dart';

// **************************************************************************
// FreezedGenerator
// **************************************************************************

// GENERATED CODE - DO NOT MODIFY BY HAND
// dart format off
T _$identity<T>(T value) => value;
/// @nodoc
mixin _$VaultCardPress {





@override
bool operator ==(Object other) {
    return identical(this, other) || (other.runtimeType == runtimeType&&other is VaultCardPress);
}


@override
int get hashCode => runtimeType.hashCode;

@override
String toString() {
    return 'VaultCardPress()';
}


}

/// @nodoc
class $VaultCardPressCopyWith<$Res>  {
$VaultCardPressCopyWith(VaultCardPress _, $Res Function(VaultCardPress) __);
}


/// Adds pattern-matching-related methods to [VaultCardPress].
extension VaultCardPressPatterns on VaultCardPress {
/// A variant of `map` that fallback to returning `orElse`.
///
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case final Subclass value:
///     return ...;
///   case _:
///     return orElse();
/// }
/// ```

@optionalTypeArgs TResult maybeMap<TResult extends Object?>({TResult Function( VaultCardPress_Linked value)?  linked,TResult Function( VaultCardPress_Pulling value)?  pulling,TResult Function( VaultCardPress_NotVaulted value)?  notVaulted,required TResult orElse(),}){
final _that = this;
switch (_that) {
case VaultCardPress_Linked() when linked != null:
return linked(_that);case VaultCardPress_Pulling() when pulling != null:
return pulling(_that);case VaultCardPress_NotVaulted() when notVaulted != null:
return notVaulted(_that);case _:
  return orElse();

}
}
/// A `switch`-like method, using callbacks.
///
/// Callbacks receives the raw object, upcasted.
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case final Subclass value:
///     return ...;
///   case final Subclass2 value:
///     return ...;
/// }
/// ```

@optionalTypeArgs TResult map<TResult extends Object?>({required TResult Function( VaultCardPress_Linked value)  linked,required TResult Function( VaultCardPress_Pulling value)  pulling,required TResult Function( VaultCardPress_NotVaulted value)  notVaulted,}){
final _that = this;
switch (_that) {
case VaultCardPress_Linked():
return linked(_that);case VaultCardPress_Pulling():
return pulling(_that);case VaultCardPress_NotVaulted():
return notVaulted(_that);}
}
/// A variant of `map` that fallback to returning `null`.
///
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case final Subclass value:
///     return ...;
///   case _:
///     return null;
/// }
/// ```

@optionalTypeArgs TResult? mapOrNull<TResult extends Object?>({TResult? Function( VaultCardPress_Linked value)?  linked,TResult? Function( VaultCardPress_Pulling value)?  pulling,TResult? Function( VaultCardPress_NotVaulted value)?  notVaulted,}){
final _that = this;
switch (_that) {
case VaultCardPress_Linked() when linked != null:
return linked(_that);case VaultCardPress_Pulling() when pulling != null:
return pulling(_that);case VaultCardPress_NotVaulted() when notVaulted != null:
return notVaulted(_that);case _:
  return null;

}
}
/// A variant of `when` that fallback to an `orElse` callback.
///
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case Subclass(:final field):
///     return ...;
///   case _:
///     return orElse();
/// }
/// ```

@optionalTypeArgs TResult maybeWhen<TResult extends Object?>({TResult Function( String contentId)?  linked,TResult Function( String contentId)?  pulling,TResult Function()?  notVaulted,required TResult orElse(),}) {final _that = this;
switch (_that) {
case VaultCardPress_Linked() when linked != null:
return linked(_that.contentId);case VaultCardPress_Pulling() when pulling != null:
return pulling(_that.contentId);case VaultCardPress_NotVaulted() when notVaulted != null:
return notVaulted();case _:
  return orElse();

}
}
/// A `switch`-like method, using callbacks.
///
/// As opposed to `map`, this offers destructuring.
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case Subclass(:final field):
///     return ...;
///   case Subclass2(:final field2):
///     return ...;
/// }
/// ```

@optionalTypeArgs TResult when<TResult extends Object?>({required TResult Function( String contentId)  linked,required TResult Function( String contentId)  pulling,required TResult Function()  notVaulted,}) {final _that = this;
switch (_that) {
case VaultCardPress_Linked():
return linked(_that.contentId);case VaultCardPress_Pulling():
return pulling(_that.contentId);case VaultCardPress_NotVaulted():
return notVaulted();}
}
/// A variant of `when` that fallback to returning `null`
///
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case Subclass(:final field):
///     return ...;
///   case _:
///     return null;
/// }
/// ```

@optionalTypeArgs TResult? whenOrNull<TResult extends Object?>({TResult? Function( String contentId)?  linked,TResult? Function( String contentId)?  pulling,TResult? Function()?  notVaulted,}) {final _that = this;
switch (_that) {
case VaultCardPress_Linked() when linked != null:
return linked(_that.contentId);case VaultCardPress_Pulling() when pulling != null:
return pulling(_that.contentId);case VaultCardPress_NotVaulted() when notVaulted != null:
return notVaulted();case _:
  return null;

}
}

}

/// @nodoc


class VaultCardPress_Linked extends VaultCardPress {
  const VaultCardPress_Linked({required this.contentId}): super._();
  

 final  String contentId;

/// Create a copy of VaultCardPress
/// with the given fields replaced by the non-null parameter values.
@JsonKey(includeFromJson: false, includeToJson: false)
@pragma('vm:prefer-inline')
$VaultCardPress_LinkedCopyWith<VaultCardPress_Linked> get copyWith => _$VaultCardPress_LinkedCopyWithImpl<VaultCardPress_Linked>(this, _$identity);



@override
bool operator ==(Object other) {
    return identical(this, other) || (other.runtimeType == runtimeType&&other is VaultCardPress_Linked&&(identical(other.contentId, contentId) || other.contentId == contentId));
}


@override
int get hashCode {
    return Object.hash(runtimeType,contentId);
}

@override
String toString() {
    return 'VaultCardPress.linked(contentId: $contentId)';
}


}

/// @nodoc
abstract mixin class $VaultCardPress_LinkedCopyWith<$Res> implements $VaultCardPressCopyWith<$Res> {
  factory $VaultCardPress_LinkedCopyWith(VaultCardPress_Linked value, $Res Function(VaultCardPress_Linked) _then) = _$VaultCardPress_LinkedCopyWithImpl;
@useResult
$Res call({
 String contentId
});




}
/// @nodoc
class _$VaultCardPress_LinkedCopyWithImpl<$Res>
    implements $VaultCardPress_LinkedCopyWith<$Res> {
  _$VaultCardPress_LinkedCopyWithImpl(this._self, this._then);

  final VaultCardPress_Linked _self;
  final $Res Function(VaultCardPress_Linked) _then;

/// Create a copy of VaultCardPress
/// with the given fields replaced by the non-null parameter values.
@pragma('vm:prefer-inline') $Res call({Object? contentId = null,}) {
  return _then(VaultCardPress_Linked(
contentId: null == contentId ? _self.contentId : contentId // ignore: cast_nullable_to_non_nullable
as String,
  ));
}


}

/// @nodoc


class VaultCardPress_Pulling extends VaultCardPress {
  const VaultCardPress_Pulling({required this.contentId}): super._();
  

 final  String contentId;

/// Create a copy of VaultCardPress
/// with the given fields replaced by the non-null parameter values.
@JsonKey(includeFromJson: false, includeToJson: false)
@pragma('vm:prefer-inline')
$VaultCardPress_PullingCopyWith<VaultCardPress_Pulling> get copyWith => _$VaultCardPress_PullingCopyWithImpl<VaultCardPress_Pulling>(this, _$identity);



@override
bool operator ==(Object other) {
    return identical(this, other) || (other.runtimeType == runtimeType&&other is VaultCardPress_Pulling&&(identical(other.contentId, contentId) || other.contentId == contentId));
}


@override
int get hashCode {
    return Object.hash(runtimeType,contentId);
}

@override
String toString() {
    return 'VaultCardPress.pulling(contentId: $contentId)';
}


}

/// @nodoc
abstract mixin class $VaultCardPress_PullingCopyWith<$Res> implements $VaultCardPressCopyWith<$Res> {
  factory $VaultCardPress_PullingCopyWith(VaultCardPress_Pulling value, $Res Function(VaultCardPress_Pulling) _then) = _$VaultCardPress_PullingCopyWithImpl;
@useResult
$Res call({
 String contentId
});




}
/// @nodoc
class _$VaultCardPress_PullingCopyWithImpl<$Res>
    implements $VaultCardPress_PullingCopyWith<$Res> {
  _$VaultCardPress_PullingCopyWithImpl(this._self, this._then);

  final VaultCardPress_Pulling _self;
  final $Res Function(VaultCardPress_Pulling) _then;

/// Create a copy of VaultCardPress
/// with the given fields replaced by the non-null parameter values.
@pragma('vm:prefer-inline') $Res call({Object? contentId = null,}) {
  return _then(VaultCardPress_Pulling(
contentId: null == contentId ? _self.contentId : contentId // ignore: cast_nullable_to_non_nullable
as String,
  ));
}


}

/// @nodoc


class VaultCardPress_NotVaulted extends VaultCardPress {
  const VaultCardPress_NotVaulted(): super._();
  






@override
bool operator ==(Object other) {
    return identical(this, other) || (other.runtimeType == runtimeType&&other is VaultCardPress_NotVaulted);
}


@override
int get hashCode => runtimeType.hashCode;

@override
String toString() {
    return 'VaultCardPress.notVaulted()';
}


}




// dart format on

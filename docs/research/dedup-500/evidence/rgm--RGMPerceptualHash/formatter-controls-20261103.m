#import <Foundation/Foundation.h>
@class L3TestResultBuilder;
@interface L3TestResult : NSObject
@property BOOL isComposite;
@property NSUInteger assertionFailureCount,exceptionCount,assertionCount,testCaseCount,line;
@property double duration;
@property NSString *name,*file;
@property NSDate *startDate,*endDate;
@end
@implementation L3TestResult
@end
@interface L3StringInflections:NSObject
+(NSString *)cardinalizeNoun:(NSString *)noun count:(NSUInteger)count;
@end
@implementation L3StringInflections
+(NSString *)cardinalizeNoun:(NSString *)noun count:(NSUInteger)count{return noun;}
@end
@interface Probe:NSObject
@property id delegate;
@property NSString *output;
-(NSString *)methodNameForTestResult:(id)result;
-(NSString *)formatTestName:(id)name;
-(void)formatter:(id)formatter didFormatResult:(NSString *)text;
@end
@implementation Probe
-(NSString *)methodNameForTestResult:(id)result{return @"owned";}
-(NSString *)formatTestName:(id)name{return name;}
-(void)formatter:(id)formatter didFormatResult:(NSString *)text{self.output=text;}
-(void)testResultBuilder:(L3TestResultBuilder *)builder testResultDidFinish:(L3TestResult *)result {
	NSString *formatted = nil;
	if (result.isComposite) {
		formatted = [NSString stringWithFormat:@"Test Suite '%@' finished at %@.\nExecuted %@, with %@ (%lu unexpected) in %.3f (%.3f) seconds\n",
					 [self formatTestName:result.name],
					 result.endDate,
					 [L3StringInflections cardinalizeNoun:@"test" count:result.testCaseCount],
					 [L3StringInflections cardinalizeNoun:@"failure" count:result.assertionFailureCount],
					 result.exceptionCount,
					 result.duration,
					 [result.endDate timeIntervalSinceDate:result.startDate]];
	} else {
		bool success = result.assertionFailureCount == 0;
		formatted = [NSString stringWithFormat:@"Test Case '%@' %@ (%.3f seconds).\n", [self methodNameForTestResult:result], success? @"passed" : @"failed", result.duration];
		if (result.assertionCount == 0)
		{
			NSString *note = [NSString stringWithFormat:@"%@:%lu: note: %@ : test case '%@' performed no assertions\n",
								 result.file,
								 result.line,
								 [self methodNameForTestResult:result],
								 result.name];
			formatted = [note stringByAppendingString:formatted];
		}
	}
	[self.delegate formatter:self didFormatResult:formatted];
}
@end
int main(void){@autoreleasepool{for(int i=0;i<3;i++){Probe *p=[Probe new];p.delegate=p;L3TestResult *r=[L3TestResult new];r.name=@"owned";r.assertionCount=1;r.exceptionCount=i==1;r.assertionFailureCount=i==2;[p testResultBuilder:nil testResultDidFinish:r];printf("%d %s",i,p.output.UTF8String);}}return 0;}
